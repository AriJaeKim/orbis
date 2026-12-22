//! Tests for on-disk catalog effort discovery, byte ceilings, symlink/reparse
//! rejection, legacy caps, validated sidecar decoding, timestamp tie-breaks,
//! and custom-vs-native withdrawal isolation.

use super::{
    MAX_CATALOG_FILE_BYTES, MAX_DRIFT_FILE_BYTES, discover_catalog_efforts, read_json_bounded,
};
use super::super::{
    DirectRequest, Provider, build_claude_resume_request_with_env, build_request_with_env,
};
use crate::catalog_drift_state::{
    CATALOG_DRIFT_FILE_NAME, CATALOG_DRIFT_SCHEMA_VERSION, CatalogDriftEntry, CatalogDriftFile,
    CatalogDriftKind, parse_catalog_drift_file,
};
use serde_json::json;
use std::{
    collections::{BTreeMap, HashMap},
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

fn valid_drift_entry(
    seq: u64,
    provider: &str,
    model_id: &str,
    detected_at_ms: i64,
    observed_efforts: &[&str],
) -> CatalogDriftEntry {
    CatalogDriftEntry {
        id: format!("mcd-{seq:016x}"),
        provider: provider.to_owned(),
        model_id: model_id.to_owned(),
        option_signature: format!("{seq:016x}"),
        kind: CatalogDriftKind::NewModel,
        observed_efforts: observed_efforts.iter().map(|s| (*s).to_owned()).collect(),
        missing_efforts: Vec::new(),
        new_options: Vec::new(),
        detected_at: "2026-12-21T10:00:00Z".to_owned(),
        detected_at_ms,
        acknowledged: false,
        acknowledged_at: None,
        acknowledged_by: None,
    }
}

fn valid_sidecar(entries: Vec<CatalogDriftEntry>) -> CatalogDriftFile {
    CatalogDriftFile {
        schema_version: CATALOG_DRIFT_SCHEMA_VERSION,
        updated_at_ms: 1_797_847_200_000,
        catalog_drift: entries,
        catalog_drift_seen_ids: Vec::new(),
        catalog_drift_seen_overflow: None,
        catalog_drift_snapshot_digests: Vec::new(),
        catalog_drift_webhook_url: None,
        connector_events: BTreeMap::new(),
    }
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

    // Validated daemon catalog_drift_state.json records novel `hyperthink` for gemini-5-neon.
    let sidecar = valid_sidecar(vec![valid_drift_entry(
        1,
        "antigravity",
        "gemini-5-neon",
        1000,
        &["high", "hyperthink"],
    )]);
    fs::write(
        daemon_dir.join(CATALOG_DRIFT_FILE_NAME),
        serde_json::to_vec(&sidecar).unwrap(),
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

    // Production build_request path admits discovered Antigravity effort slug from sidecar.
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
    let sidecar = valid_sidecar(vec![valid_drift_entry(
        1,
        "antigravity",
        "gemini-helium",
        1000,
        &["low", "medium", "high", "xhigh", "max", "hyperthink"],
    )]);
    fs::write(
        daemon_dir.join(CATALOG_DRIFT_FILE_NAME),
        serde_json::to_vec(&sidecar).unwrap(),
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

    // 3. >4 MiB catalog cache and >1 MiB catalog_drift_state.json must be rejected.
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
    let drift_bytes = serde_json::to_vec(&valid_sidecar(vec![valid_drift_entry(
        1,
        "antigravity",
        "gemini-5-neon",
        1000,
        &["high", "hyperthink"],
    )]))
    .unwrap();
    let mut oversize_drift = Vec::with_capacity(MAX_DRIFT_FILE_BYTES + 1);
    oversize_drift.extend_from_slice(&drift_bytes[..drift_bytes.len() - 1]);
    oversize_drift.resize(MAX_DRIFT_FILE_BYTES, b' ');
    oversize_drift.push(b'}');
    assert_eq!(oversize_drift.len(), MAX_DRIFT_FILE_BYTES + 1);
    fs::write(daemon_dir.join(CATALOG_DRIFT_FILE_NAME), &oversize_drift).unwrap();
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
fn rejects_malformed_catalog_drift_sidecar_fail_closed() {
    let root = temp_dir("malformed_sidecar");
    let skill_dir = root.join("skill");
    let daemon_dir = skill_dir.join("daemon");
    fs::create_dir_all(&daemon_dir).unwrap();
    let sidecar_path = daemon_dir.join(CATALOG_DRIFT_FILE_NAME);
    let env = make_env(&[("FW_SKILL_DIR", skill_dir)]);

    let valid_entry_val = serde_json::to_value(valid_drift_entry(
        1,
        "antigravity",
        "gemini-5-neon",
        1000,
        &["high", "hyperthink"],
    ))
    .unwrap();

    // 1. Unsupported schema version.
    let bad_version = json!({
        "schema_version": 99,
        "updated_at_ms": 1000,
        "catalog_drift": [valid_entry_val],
    });
    // 2. Missing required fields (`schema_version`, `updated_at_ms`, `id`, `option_signature`).
    let missing_required = json!({
        "catalog_drift": [{
            "provider": "antigravity",
            "model_id": "gemini-5-neon",
            "observed_efforts": ["high", "hyperthink"]
        }]
    });
    // 3. Duplicate entries (same `id` and `(provider, model_id, option_signature)`).
    let duplicate_entries = json!({
        "schema_version": 1,
        "updated_at_ms": 1000,
        "catalog_drift": [valid_entry_val, valid_entry_val],
    });
    // 4. Malformed overflow (bad length, uppercase, duplicate chunks, empty string).
    let bad_overflow_short = json!({
        "schema_version": 1,
        "updated_at_ms": 1000,
        "catalog_drift": [valid_entry_val],
        "catalog_drift_seen_overflow": "deadbeef",
    });
    let bad_overflow_dup = json!({
        "schema_version": 1,
        "updated_at_ms": 1000,
        "catalog_drift": [valid_entry_val],
        "catalog_drift_seen_overflow": "0123456789abcdef0123456789abcdef",
    });
    let bad_overflow_empty = json!({
        "schema_version": 1,
        "updated_at_ms": 1000,
        "catalog_drift": [valid_entry_val],
        "catalog_drift_seen_overflow": "",
    });
    // 5. Unknown extra field (`deny_unknown_fields`).
    let unknown_field = json!({
        "schema_version": 1,
        "updated_at_ms": 1000,
        "catalog_drift": [valid_entry_val],
        "unexpected_extra": true,
    });
    // 6. Non-loopback webhook URL.
    let bad_webhook = json!({
        "schema_version": 1,
        "updated_at_ms": 1000,
        "catalog_drift": [valid_entry_val],
        "catalog_drift_webhook_url": "http://example.com/hook",
    });

    for (label, doc) in [
        ("bad_version", bad_version),
        ("missing_required", missing_required),
        ("duplicate_entries", duplicate_entries),
        ("bad_overflow_short", bad_overflow_short),
        ("bad_overflow_dup", bad_overflow_dup),
        ("bad_overflow_empty", bad_overflow_empty),
        ("unknown_field", unknown_field),
        ("bad_webhook", bad_webhook),
    ] {
        let bytes = serde_json::to_vec(&doc).unwrap();
        assert!(
            parse_catalog_drift_file(&bytes).is_err(),
            "{label} must fail shared decoder validation"
        );
        fs::write(&sidecar_path, &bytes).unwrap();
        assert!(
            discover_catalog_efforts(Provider::Agy, "gemini-5-neon", Some("hyperthink"), &env)
                .is_empty(),
            "{label} must be rejected fail-closed by CLI reader"
        );
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn withdrawn_efforts_and_readvertised_entries_work_with_validated_sidecar() {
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
    // Validated sidecar has stale `ultracode` for claude-opus-5-6 AND older/newer
    // entries for gemini-5-neon where `hyperthink` was withdrawn.
    let sidecar = valid_sidecar(vec![
        valid_drift_entry(1, "claudeAgent", "claude-opus-5-6", 1000, &["high", "ultracode"]),
        valid_drift_entry(2, "antigravity", "gemini-5-neon", 1000, &["high", "hyperthink"]),
        valid_drift_entry(3, "antigravity", "gemini-5-neon", 2000, &["high"]),
    ]);
    fs::write(
        daemon_dir.join(CATALOG_DRIFT_FILE_NAME),
        serde_json::to_vec(&sidecar).unwrap(),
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

    // After re-advertising `hyperthink`, daemon sync updates BOTH E1 and newer E2,
    // so CLI discovery reading the latest entry surfaces `hyperthink` cleanly.
    let readvertised = valid_sidecar(vec![
        valid_drift_entry(2, "antigravity", "gemini-5-neon", 1000, &["high", "hyperthink"]),
        valid_drift_entry(3, "antigravity", "gemini-5-neon", 2000, &["high", "hyperthink"]),
    ]);
    fs::write(
        daemon_dir.join(CATALOG_DRIFT_FILE_NAME),
        serde_json::to_vec(&readvertised).unwrap(),
    )
    .unwrap();
    assert!(
        build_request_with_env(Provider::Agy, "gemini-5-neon", Some("hyperthink"), "hi", &env)
            .is_ok()
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn prefers_timestamped_cache_and_aligns_equal_timestamp_tie_break() {
    let root = temp_dir("cache_ts_tiebreak");
    let t3_caches = root.join("t3").join("caches");
    let codex_home = root.join("codex");
    fs::create_dir_all(&t3_caches).unwrap();
    fs::create_dir_all(&codex_home).unwrap();
    let env = make_env(&[
        ("T3CODE_HOME", root.join("t3")),
        ("CODEX_HOME", codex_home.clone()),
    ]);

    let write_t3 = |checked_at: Option<&str>, efforts: &[&str]| {
        let mut obj = json!({
            "enabled": true,
            "installed": true,
            "status": "ready",
            "models": [{
                "slug": "gpt-6.4-nova",
                "capabilities": {
                    "optionDescriptors": [{
                        "id": "reasoningEffort",
                        "options": efforts.iter().map(|e| json!({"id": e})).collect::<Vec<_>>()
                    }]
                }
            }]
        });
        if let Some(ts) = checked_at {
            obj["checkedAt"] = json!(ts);
        }
        fs::write(t3_caches.join("codex.json"), serde_json::to_vec(&obj).unwrap()).unwrap();
    };
    let write_codex = |fetched_at: Option<&str>, efforts: &[&str]| {
        let mut obj = json!({
            "models": [{
                "slug": "gpt-6.4-nova",
                "visibility": "list",
                "supported_reasoning_levels": efforts.iter().map(|e| json!({"effort": e})).collect::<Vec<_>>()
            }]
        });
        if let Some(ts) = fetched_at {
            obj["fetched_at"] = json!(ts);
        }
        fs::write(codex_home.join("models_cache.json"), serde_json::to_vec(&obj).unwrap()).unwrap();
    };

    // 1. Timestamped T3 beats untimestamped Codex.
    write_t3(Some("2026-12-22T10:00:00Z"), &["high"]);
    write_codex(None, &["high", "deepthink"]);
    assert!(
        build_request_with_env(Provider::Codex, "gpt-6.4-nova", Some("deepthink"), "hi", &env)
            .is_err(),
        "timestamped T3 withdrawal must beat untimestamped Codex cache"
    );

    // 2. Timestamped Codex beats untimestamped T3.
    write_t3(None, &["high", "deepthink"]);
    write_codex(Some("2026-12-22T10:00:00Z"), &["high"]);
    assert!(
        build_request_with_env(Provider::Codex, "gpt-6.4-nova", Some("deepthink"), "hi", &env)
            .is_err(),
        "timestamped Codex withdrawal must beat untimestamped T3 cache"
    );

    // 3. Equal timestamps (`codex_ts == t3_ts`): T3 wins (`codex_ts > t3_ts` is false).
    write_t3(Some("2026-12-22T10:00:00Z"), &["high"]);
    write_codex(Some("2026-12-22T10:00:00Z"), &["high", "deepthink"]);
    assert!(
        build_request_with_env(Provider::Codex, "gpt-6.4-nova", Some("deepthink"), "hi", &env)
            .is_err(),
        "equal timestamps must prefer T3 cache (aligned with model_catalog_routes)"
    );
    write_t3(Some("2026-12-22T10:00:00Z"), &["high", "deepthink"]);
    write_codex(Some("2026-12-22T10:00:00Z"), &["high"]);
    assert!(
        build_request_with_env(Provider::Codex, "gpt-6.4-nova", Some("deepthink"), "hi", &env)
            .is_ok(),
        "equal timestamps must prefer T3 cache when T3 advertises the effort"
    );

    // 4. Strictly newer Codex (`codex_ts > t3_ts`) wins.
    write_t3(Some("2026-12-22T10:00:00Z"), &["high"]);
    write_codex(Some("2026-12-22T10:00:01Z"), &["high", "deepthink"]);
    assert!(
        build_request_with_env(Provider::Codex, "gpt-6.4-nova", Some("deepthink"), "hi", &env)
            .is_ok(),
        "strictly newer Codex cache must win"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn custom_providers_cannot_override_live_native_withdrawals_or_leak_unscoped() {
    let root = temp_dir("custom_vs_native_isolation");
    let t3_caches = root.join("t3").join("caches");
    let skill_dir = root.join("skill");
    let daemon_dir = skill_dir.join("daemon");
    fs::create_dir_all(&t3_caches).unwrap();
    fs::create_dir_all(&daemon_dir).unwrap();

    // Live native Claude cache withdrew `ultracode` from `claude-opus-5-6`.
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

    // Unrelated custom anthropic_compatible provider still lists `ultracode` for the same slug.
    fs::write(
        daemon_dir.join("custom-providers.json"),
        serde_json::to_vec(&json!({
            "schema_version": 1,
            "providers": [{
                "id": "my-proxy",
                "display_name": "My Proxy",
                "kind": "anthropic_compatible",
                "base_url": "https://proxy.example.com",
                "ingested_models": [{
                    "id": "claude-opus-5-6",
                    "ttft_ms": null,
                    "tokens_per_sec": null,
                    "supports_tools": true,
                    "supports_json_mode": false,
                    "supports_vision": true,
                    "supports_thinking": true,
                    "context_window": 200000,
                    "effort_levels": ["high", "ultracode"],
                    "speed_probed": false,
                    "ingested_at": "2026-12-21T10:00:00Z"
                }],
                "created_at": "2026-12-21T10:00:00Z",
                "updated_at": "2026-12-21T10:00:00Z"
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    let env = make_env(&[
        ("T3CODE_HOME", root.join("t3")),
        ("FW_SKILL_DIR", skill_dir.clone()),
    ]);

    // 1. Live native Claude withdrawal MUST NOT be overridden by unrelated custom provider.
    assert!(
        build_request_with_env(Provider::Claude, "claude-opus-5-6", Some("ultracode"), "hi", &env)
            .is_err(),
        "unrelated custom provider must not override live native withdrawal"
    );

    // 2. Even without native cache present, unqualified native slug must not inherit
    //    efforts from an unrelated custom provider ID.
    let env_no_t3 = make_env(&[("FW_SKILL_DIR", skill_dir)]);
    assert!(
        build_request_with_env(
            Provider::Claude,
            "claude-opus-5-6",
            Some("ultracode"),
            "hi",
            &env_no_t3,
        )
        .is_err(),
        "unqualified native slug must not inherit efforts from unrelated custom provider"
    );

    // 3. Explicitly provider-scoped custom model (`my-proxy/claude-opus-5-6`) DOES match `my-proxy`.
    assert!(
        build_request_with_env(
            Provider::Claude,
            "my-proxy/claude-opus-5-6",
            Some("ultracode"),
            "hi",
            &env,
        )
        .is_ok(),
        "explicitly scoped custom provider prefix must match its own custom provider record"
    );
    // 4. Different custom prefix (`other-proxy/claude-opus-5-6`) stays isolated.
    assert!(
        build_request_with_env(
            Provider::Claude,
            "other-proxy/claude-opus-5-6",
            Some("ultracode"),
            "hi",
            &env,
        )
        .is_err(),
        "unrelated custom prefix must not borrow efforts from my-proxy"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn newer_authoritative_cache_omitting_withdrawn_model_is_never_resurrected() {
    let root = temp_dir("authoritative_model_omission");
    let t3_caches = root.join("t3").join("caches");
    let codex_home = root.join("codex");
    let skill_dir = root.join("skill");
    let daemon_dir = skill_dir.join("daemon");
    fs::create_dir_all(&t3_caches).unwrap();
    fs::create_dir_all(&codex_home).unwrap();
    fs::create_dir_all(&daemon_dir).unwrap();

    // Seed historical drift entry advertising `deepthink` for `gpt-6.4-nova`
    // to also verify authoritative live omission prevents drift resurrection.
    let sidecar = valid_sidecar(vec![valid_drift_entry(
        1,
        "codex",
        "gpt-6.4-nova",
        1000,
        &["high", "deepthink"],
    )]);
    fs::write(
        daemon_dir.join(CATALOG_DRIFT_FILE_NAME),
        serde_json::to_vec(&sidecar).unwrap(),
    )
    .unwrap();

    let env = make_env(&[
        ("T3CODE_HOME", root.join("t3")),
        ("CODEX_HOME", codex_home.clone()),
        ("FW_SKILL_DIR", skill_dir),
    ]);

    // Direction 1: Newer Codex cache omits `gpt-6.4-nova`; older T3 cache still advertises `deepthink`.
    fs::write(
        t3_caches.join("codex.json"),
        serde_json::to_vec(&json!({
            "instanceId": "codex",
            "enabled": true,
            "installed": true,
            "status": "ready",
            "checkedAt": "2026-12-22T09:00:00Z",
            "models": [{
                "slug": "gpt-6.4-nova",
                "capabilities": {
                    "optionDescriptors": [{
                        "id": "reasoningEffort",
                        "options": [{"id": "high"}, {"id": "deepthink"}]
                    }]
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
                "slug": "gpt-6.3-astra",
                "visibility": "list",
                "supported_reasoning_levels": [{"effort": "high"}]
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(
        build_request_with_env(Provider::Codex, "gpt-6.4-nova", Some("deepthink"), "hi", &env)
            .is_err(),
        "older T3 cache must not resurrect withdrawn model omitted by newer Codex cache"
    );

    // Direction 2: Newer T3 cache omits `gpt-6.4-nova`; older Codex cache still advertises `deepthink`.
    fs::write(
        t3_caches.join("codex.json"),
        serde_json::to_vec(&json!({
            "instanceId": "codex",
            "enabled": true,
            "installed": true,
            "status": "ready",
            "checkedAt": "2026-12-22T11:00:00Z",
            "models": [{
                "slug": "gpt-6.3-astra",
                "capabilities": {
                    "optionDescriptors": [{
                        "id": "reasoningEffort",
                        "options": [{"id": "high"}]
                    }]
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
                "supported_reasoning_levels": [{"effort": "high"}, {"effort": "deepthink"}]
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(
        build_request_with_env(Provider::Codex, "gpt-6.4-nova", Some("deepthink"), "hi", &env)
            .is_err(),
        "older Codex cache must not resurrect withdrawn model omitted by newer T3 cache"
    );

    let _ = fs::remove_dir_all(&root);
}

#[path = "catalog_efforts_validation_tests.rs"]
mod validation_tests;
