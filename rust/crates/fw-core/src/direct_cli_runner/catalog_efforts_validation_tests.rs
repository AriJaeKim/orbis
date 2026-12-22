//! Regression tests for r8 CLI catalog effort validation findings:
//! - T3 cache `instanceId` ownership checks and configured alternate instances.
//! - Shared canonical `custom-providers.json` decoding (schema version,
//!   duplicate IDs, unknown fields, and malformed records).
//! - Gating native cache reads on `allow_native_caches`.

use super::{make_env, temp_dir};
use crate::{
    custom_providers_state::parse_custom_providers_document,
    direct_cli_runner::{Provider, build_request_with_env},
};
use serde_json::{Value, json};
use std::fs;

fn valid_custom_provider_record(id: &str) -> Value {
    json!({
        "id": id,
        "display_name": format!("Provider {id}"),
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
    })
}

#[test]
fn rejects_mismatched_t3_instance_id_and_accepts_configured_alternate_instance() {
    let root = temp_dir("t3_instance_validation");
    let t3_caches = root.join("t3").join("caches");
    let skill_dir = root.join("skill");
    fs::create_dir_all(&t3_caches).unwrap();
    fs::create_dir_all(&skill_dir).unwrap();

    // 1. Default `claudeAgent.json` with mismatched `instanceId` must be rejected.
    fs::write(
        t3_caches.join("claudeAgent.json"),
        serde_json::to_vec(&json!({
            "instanceId": "other_claude_instance",
            "enabled": true,
            "installed": true,
            "status": "ready",
            "checkedAt": "2026-12-22T10:00:00Z",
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
        .unwrap(),
    )
    .unwrap();

    let env = make_env(&[
        ("T3CODE_HOME", root.join("t3")),
        ("FW_SKILL_DIR", skill_dir.clone()),
    ]);
    assert!(
        build_request_with_env(Provider::Claude, "claude-opus-5-6", Some("ultracode"), "hi", &env)
            .is_err(),
        "ready T3 cache belonging to another instanceId must be rejected"
    );

    // 2. Configure an alternate instance ID in `<skill_dir>/config.json` and
    //    populate `<T3CODE_HOME>/caches/claude_alt.json` with matching `instanceId`.
    fs::write(
        skill_dir.join("config.json"),
        serde_json::to_vec(&json!({
            "t3_provider_instance_ids": {
                "claude": "claude_alt"
            }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        t3_caches.join("claude_alt.json"),
        serde_json::to_vec(&json!({
            "instanceId": "claude_alt",
            "enabled": true,
            "installed": true,
            "status": "ready",
            "checkedAt": "2026-12-22T10:00:00Z",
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
        .unwrap(),
    )
    .unwrap();
    assert!(
        build_request_with_env(Provider::Claude, "claude-opus-5-6", Some("ultracode"), "hi", &env)
            .is_ok(),
        "correctly configured alternate T3 instance with matching instanceId must be accepted"
    );

    // 3. Alternate instance file with wrong `instanceId` must fail closed.
    fs::write(
        t3_caches.join("claude_alt.json"),
        serde_json::to_vec(&json!({
            "instanceId": "claudeAgent",
            "enabled": true,
            "installed": true,
            "status": "ready",
            "checkedAt": "2026-12-22T10:00:00Z",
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
        .unwrap(),
    )
    .unwrap();
    assert!(
        build_request_with_env(Provider::Claude, "claude-opus-5-6", Some("ultracode"), "hi", &env)
            .is_err(),
        "alternate T3 cache with mismatched instanceId must be rejected"
    );

    // 4. Malformed `t3_provider_instance_ids` in config.json must fail closed
    //    rather than silently falling back to default `claudeAgent.json`.
    fs::write(
        t3_caches.join("claudeAgent.json"),
        serde_json::to_vec(&json!({
            "instanceId": "claudeAgent",
            "enabled": true,
            "installed": true,
            "status": "ready",
            "checkedAt": "2026-12-22T10:00:00Z",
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
        .unwrap(),
    )
    .unwrap();
    fs::write(
        skill_dir.join("config.json"),
        serde_json::to_vec(&json!({
            "t3_provider_instance_ids": {
                "claude": ""
            }
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(
        build_request_with_env(Provider::Claude, "claude-opus-5-6", Some("ultracode"), "hi", &env)
            .is_err(),
        "malformed t3_provider_instance_ids config must fail closed"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn rejects_invalid_custom_providers_documents_even_with_valid_effort_slugs() {
    let root = temp_dir("custom_providers_validation");
    let skill_dir = root.join("skill");
    let daemon_dir = skill_dir.join("daemon");
    fs::create_dir_all(&daemon_dir).unwrap();
    let path = daemon_dir.join("custom-providers.json");
    let env = make_env(&[("FW_SKILL_DIR", skill_dir)]);

    let valid_record = valid_custom_provider_record("my-proxy");

    // 0. Sanity: valid canonical document is accepted for scoped custom prefix.
    let valid_doc = json!({
        "schema_version": 1,
        "providers": [valid_record]
    });
    let valid_bytes = serde_json::to_vec(&valid_doc).unwrap();
    assert!(parse_custom_providers_document(&valid_bytes).is_ok());
    fs::write(&path, &valid_bytes).unwrap();
    assert!(
        build_request_with_env(
            Provider::Claude,
            "my-proxy/claude-opus-5-6",
            Some("ultracode"),
            "hi",
            &env,
        )
        .is_ok()
    );

    // 1. Unsupported schema_version.
    let bad_version = json!({
        "schema_version": 2,
        "providers": [valid_custom_provider_record("my-proxy")]
    });
    // 2. Duplicate provider IDs.
    let duplicate_ids = json!({
        "schema_version": 1,
        "providers": [
            valid_custom_provider_record("my-proxy"),
            valid_custom_provider_record("my-proxy")
        ]
    });
    // 3. Unknown top-level field.
    let unknown_root = json!({
        "schema_version": 1,
        "providers": [valid_custom_provider_record("my-proxy")],
        "unexpected_root": true
    });
    // 4. Unknown provider record field.
    let mut unknown_rec = valid_custom_provider_record("my-proxy");
    unknown_rec["unexpected_field"] = json!("boom");
    let unknown_record = json!({
        "schema_version": 1,
        "providers": [unknown_rec]
    });
    // 5. Unknown ingested model field.
    let mut unknown_model_rec = valid_custom_provider_record("my-proxy");
    unknown_model_rec["ingested_models"][0]["extra_flag"] = json!(true);
    let unknown_model = json!({
        "schema_version": 1,
        "providers": [unknown_model_rec]
    });
    // 6. Malformed record missing required fields (base_url/display_name/timestamps).
    let missing_fields = json!({
        "schema_version": 1,
        "providers": [{
            "id": "my-proxy",
            "kind": "anthropic_compatible",
            "ingested_models": [{
                "id": "claude-opus-5-6",
                "effort_levels": ["high", "ultracode"]
            }]
        }]
    });
    // 7. Malformed record with insecure non-loopback http:// base_url.
    let mut bad_url_rec = valid_custom_provider_record("my-proxy");
    bad_url_rec["base_url"] = json!("http://proxy.example.com");
    let bad_url = json!({
        "schema_version": 1,
        "providers": [bad_url_rec]
    });
    // 8. Malformed record with invalid RFC 3339 timestamp.
    let mut bad_ts_rec = valid_custom_provider_record("my-proxy");
    bad_ts_rec["created_at"] = json!("not-a-timestamp");
    let bad_ts = json!({
        "schema_version": 1,
        "providers": [bad_ts_rec]
    });

    for (label, doc) in [
        ("bad_version", bad_version),
        ("duplicate_ids", duplicate_ids),
        ("unknown_root", unknown_root),
        ("unknown_record", unknown_record),
        ("unknown_model", unknown_model),
        ("missing_fields", missing_fields),
        ("bad_url", bad_url),
        ("bad_ts", bad_ts),
    ] {
        let bytes = serde_json::to_vec(&doc).unwrap();
        assert!(
            parse_custom_providers_document(&bytes).is_err(),
            "{label} must fail shared custom-providers decoder"
        );
        fs::write(&path, &bytes).unwrap();
        assert!(
            build_request_with_env(
                Provider::Claude,
                "my-proxy/claude-opus-5-6",
                Some("ultracode"),
                "hi",
                &env,
            )
            .is_err(),
            "{label} must be rejected fail-closed by CLI reader"
        );
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn unrelated_custom_provider_prefix_skips_native_cache_disk_reads() {
    let root = temp_dir("custom_prefix_skips_native_io");
    let t3_caches = root.join("t3").join("caches");
    let codex_home = root.join("codex");
    let skill_dir = root.join("skill");
    let daemon_dir = skill_dir.join("daemon");
    fs::create_dir_all(&t3_caches).unwrap();
    fs::create_dir_all(&codex_home).unwrap();
    fs::create_dir_all(&daemon_dir).unwrap();

    // Native caches are valid and OMIT `claude-opus-5-6` / `gpt-6.4-nova`,
    // while `config.json` has malformed `t3_provider_instance_ids`.
    // Because `my-proxy/...` is an unrelated custom-provider prefix,
    // `allow_native_caches` is false and native cache/config disk reads are skipped.
    fs::write(
        skill_dir.join("config.json"),
        b"{\"t3_provider_instance_ids\":{\"claude\":\"\"}}",
    )
    .unwrap();
    fs::write(
        t3_caches.join("claudeAgent.json"),
        serde_json::to_vec(&json!({
            "instanceId": "claudeAgent",
            "enabled": true,
            "installed": true,
            "status": "ready",
            "checkedAt": "2026-12-22T12:00:00Z",
            "models": []
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        codex_home.join("models_cache.json"),
        serde_json::to_vec(&json!({
            "fetched_at": "2026-12-22T12:00:00Z",
            "models": []
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        daemon_dir.join("custom-providers.json"),
        serde_json::to_vec(&json!({
            "schema_version": 1,
            "providers": [valid_custom_provider_record("my-proxy")]
        }))
        .unwrap(),
    )
    .unwrap();

    let env = make_env(&[
        ("T3CODE_HOME", root.join("t3")),
        ("CODEX_HOME", codex_home),
        ("FW_SKILL_DIR", skill_dir),
    ]);
    assert!(
        build_request_with_env(
            Provider::Claude,
            "my-proxy/claude-opus-5-6",
            Some("ultracode"),
            "hi",
            &env,
        )
        .is_ok(),
        "unrelated custom prefix must skip native cache reads and resolve via custom-providers.json"
    );

    let _ = fs::remove_dir_all(&root);
}
