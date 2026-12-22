//! Rollback compatibility tests verifying `model_registry.json` strictly matches
//! base `bb4a0497` on-disk schema (`#[serde(deny_unknown_fields)]`) while extension
//! fields round-trip through `model_registry_extensions.json`.

use super::*;
use chrono::TimeZone;
use std::fs;

// Frozen base `bb4a0497` structs with `#[serde(deny_unknown_fields)]` and NO `supported_effort_levels`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BaseCapabilities {
    context_window_tokens: Option<u64>,
    max_output_tokens: Option<u64>,
    #[allow(dead_code)]
    supports_tools: Option<bool>,
    #[allow(dead_code)]
    supports_vision: Option<bool>,
    #[allow(dead_code)]
    supports_reasoning_effort: Option<bool>,
    #[allow(dead_code)]
    supports_prompt_cache: Option<bool>,
}

impl BaseCapabilities {
    fn valid(&self) -> bool {
        self.context_window_tokens != Some(0) && self.max_output_tokens != Some(0)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BaseObservation {
    #[serde(default)]
    #[allow(dead_code)]
    worker: Option<serde_json::Value>,
    input_tokens: Option<u64>,
    cached_tokens: Option<u64>,
    #[allow(dead_code)]
    output_tokens: Option<u64>,
    #[allow(dead_code)]
    ttft_ms: Option<u64>,
    #[allow(dead_code)]
    first_pass_accepted: Option<bool>,
    capabilities: BaseCapabilities,
    #[allow(dead_code)]
    cost_preset: Option<CostPreset>,
}

impl BaseObservation {
    fn valid(&self) -> bool {
        self.capabilities.valid()
            && self
                .cached_tokens
                .is_none_or(|n| self.input_tokens.is_some_and(|i| n <= i))
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BaseModel {
    model_id: String,
    provider_id: String,
    family: String,
    #[allow(dead_code)]
    discovered_at: DateTime<Utc>,
    #[allow(dead_code)]
    source: Source,
    #[allow(dead_code)]
    provenance: Provenance,
    #[allow(dead_code)]
    probe_status: Status,
    capabilities: BaseCapabilities,
    efficiency_profile: Profile,
    samples: Vec<BaseObservation>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BaseDocument {
    schema_version: u32,
    models: Vec<BaseModel>,
    attempts: Vec<DateTime<Utc>>,
}

impl BaseDocument {
    fn validate(&self) -> bool {
        let mut keys = std::collections::HashSet::new();
        self.schema_version == 1
            && self.attempts.len() <= MAX_PROBES_PER_HOUR
            && self.models.iter().all(|m| {
                valid_id(&m.model_id)
                    && valid_id(&m.provider_id)
                    && valid_id(&m.family)
                    && m.capabilities.valid()
                    && m.samples.len() <= WINDOW
                    && m.samples.iter().all(BaseObservation::valid)
                    && m.efficiency_profile.sample_count == m.samples.len()
                    && keys.insert((&m.provider_id, &m.model_id))
            })
    }
}

fn fixed_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 7, 10, 0, 0).unwrap()
}

#[test]
fn model_registry_on_disk_is_base_bb4a0497_rollback_compatible() {
    let root = crate::storage::tests::temp_root("model-registry-rollback");
    let store = crate::provider_ingest::CustomProviderStore::new(&root);
    let registry = &store.registry;

    // 1. Seed discovered models: one with restricted effort levels, one with disabled reasoning.
    registry
        .ingest_discovered_models(
            "claudeAgent",
            [
                (
                    "claude-opus-5-6",
                    Capabilities {
                        context_window_tokens: Some(200_000),
                        supports_tools: Some(true),
                        supports_reasoning_effort: Some(true),
                        supported_effort_levels: Some(vec![
                            "low".into(),
                            "medium".into(),
                            "high".into(),
                        ]),
                        ..Default::default()
                    },
                ),
                (
                    "claude-sonnet-5-6",
                    Capabilities {
                        supports_reasoning_effort: Some(false),
                        ..Default::default()
                    },
                ),
            ],
            fixed_now(),
        )
        .unwrap();

    let effort_only = Observation {
        capabilities: Capabilities {
            supported_effort_levels: Some(vec!["low".into()]),
            ..Default::default()
        },
        ..Default::default()
    };
    let before = fs::read(root.join(FILE)).unwrap();
    assert!(matches!(registry.record_live_observation("claude-opus-5-6", effort_only), Err(Error::Invalid)));
    assert_eq!(before, fs::read(root.join(FILE)).unwrap());

    // 2. Record a live observation whose capabilities also carry supported_effort_levels.
    registry
        .record(
            "claude-opus-5-6",
            Some("claudeAgent"),
            Observation {
                input_tokens: Some(100),
                output_tokens: Some(40),
                capabilities: Capabilities {
                    supports_reasoning_effort: Some(true),
                    supported_effort_levels: Some(vec!["low".into(), "high".into()]),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .unwrap();

    // 3. Pin claude-opus-5-6 and add a user_custom model with supported_effort_levels via HTTP.
    let empty = json!({});
    let snap = crate::http::Snapshot {
        status: &empty,
        providers: &empty,
    };
    let tok = crate::http::BearerToken::new("test-secret-token-0123456789abcdef01").unwrap();
    let call = |method: &str, path: &str, body: &str| {
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\
             Authorization: Bearer test-secret-token-0123456789abcdef01\r\n\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let res = crate::http::route_with_custom_providers(
            req.as_bytes(),
            &snap,
            Some(&store),
            None,
            None,
            Some(&tok),
            fixed_now(),
        );
        assert_eq!(res.status, 200, "{method} {path}: {}", String::from_utf8_lossy(&res.body));
    };
    call(
        "PUT",
        "/v1/models/registry/claude-opus-5-6?provider_id=claudeAgent",
        r#"{"capabilities":{"supported_effort_levels":["low","high"]},"pinned_by_user":true}"#,
    );
    call(
        "POST",
        "/v1/models/registry",
        r#"{"provider_id":"claude","model_id":"claude-opus-5-6","capabilities":{"supports_reasoning_effort":true,"supported_effort_levels":["low","medium","high","ultrathink"]}}"#,
    );

    // 4. Verify exact on-disk model_registry.json bytes deserialize & validate under frozen bb4a0497 structs.
    let raw_bytes = fs::read(root.join(FILE)).unwrap();
    let raw_text = std::str::from_utf8(&raw_bytes).unwrap();
    assert!(
        !raw_text.contains("supported_effort_levels"),
        "model_registry.json must not contain unknown field supported_effort_levels: {raw_text}"
    );
    let base_doc: BaseDocument =
        serde_json::from_slice(&raw_bytes).expect("base bb4a0497 must deserialize model_registry.json");
    assert!(base_doc.validate(), "base bb4a0497 validator must accept model_registry.json");
    assert_eq!(base_doc.models.len(), 3);

    // 5. Verify sidecar exists and fresh ModelRegistry reloads full extension state & API views.
    assert!(root.join(EXTENSIONS_FILE).is_file());
    let reloaded = ModelRegistry::new(&root).list().unwrap();
    let opus = reloaded
        .iter()
        .find(|m| m.provider_id == "claudeAgent" && m.model_id == "claude-opus-5-6")
        .unwrap();
    assert!(opus.efficiency_profile.pinned_by_user);
    assert_eq!(
        opus.capabilities.supported_effort_levels,
        Some(vec!["low".into(), "high".into()])
    );
    assert_eq!(
        opus.view()["supported_effort_levels"],
        json!(["low", "high"])
    );
    let custom = reloaded
        .iter()
        .find(|m| m.provider_id == "claude" && m.model_id == "claude-opus-5-6")
        .unwrap();
    assert_eq!(custom.source, Source::UserCustom);
    assert_eq!(
        custom.capabilities.supported_effort_levels,
        Some(vec!["low".into(), "medium".into(), "high".into(), "ultrathink".into()])
    );
    let sonnet = reloaded
        .iter()
        .find(|m| m.provider_id == "claudeAgent" && m.model_id == "claude-sonnet-5-6")
        .unwrap();
    assert_eq!(sonnet.capabilities.supports_reasoning_effort, Some(false));
    assert_eq!(sonnet.capabilities.supported_effort_levels, None);

    // A PUT stages the next sidecar before replacing the primary.
    let old_ext = fs::read(root.join(EXTENSIONS_FILE)).unwrap();
    call(
        "PUT",
        "/v1/models/registry/claude-opus-5-6?provider_id=claude",
        r#"{"capabilities":{"supports_reasoning_effort":false}}"#,
    );
    let next = fs::read(root.join(FILE)).unwrap();
    let next_ext = fs::read(root.join(EXTENSIONS_FILE)).unwrap();
    let union = storage::model_sidecar::stage(&old_ext, &next, &next_ext).unwrap();
    fs::write(root.join(EXTENSIONS_FILE), union).unwrap();
    fs::write(root.join(FILE), &raw_bytes).unwrap();
    assert_eq!(json!(registry.list().unwrap()), json!(reloaded));
    fs::write(root.join(EXTENSIONS_FILE), old_ext).unwrap();

    // 6. Simulate a rolled-back bb4a0497 daemon disabling reasoning on claude-opus-5-6 directly in model_registry.json:
    // rolling forward must NOT resurrect stale supported_effort_levels from the sidecar.
    let mut disk_json: Value = serde_json::from_slice(&raw_bytes).unwrap();
    for m in disk_json["models"].as_array_mut().unwrap() {
        if m["provider_id"] == "claudeAgent" && m["model_id"] == "claude-opus-5-6" {
            m["capabilities"]["supports_reasoning_effort"] = json!(false);
        }
    }
    fs::write(root.join(FILE), serde_json::to_vec(&disk_json).unwrap()).unwrap();
    let after_rollback = ModelRegistry::new(&root).list().unwrap();
    let opus_after = after_rollback
        .iter()
        .find(|m| m.provider_id == "claudeAgent" && m.model_id == "claude-opus-5-6")
        .unwrap();
    assert_eq!(opus_after.capabilities.supports_reasoning_effort, Some(false));
    assert_eq!(opus_after.capabilities.supported_effort_levels, None);

    // A legacy delete and recreate leaves the old sidecar behind.
    let mut recreated = disk_json.clone();
    let models = recreated["models"].as_array_mut().unwrap();
    let mut custom = models.remove(models.iter().position(|m| m["provider_id"] == "claude").unwrap());
    fs::write(root.join(FILE), serde_json::to_vec(&recreated).unwrap()).unwrap();
    custom["discovered_at"] = json!("2026-12-08T10:00:00Z");
    recreated["models"].as_array_mut().unwrap().push(custom);
    fs::write(root.join(FILE), serde_json::to_vec(&recreated).unwrap()).unwrap();
    assert!(registry.list().unwrap().iter().find(|m| m.provider_id == "claude").unwrap()
        .capabilities.supported_effort_levels.is_none());
    fs::write(root.join(FILE), serde_json::to_vec(&disk_json).unwrap()).unwrap();

    // 7. Clearing remaining extension entries via PUT persists cleanly on reload.
    call(
        "PUT",
        "/v1/models/registry/claude-opus-5-6?provider_id=claude",
        r#"{"capabilities":{"supports_reasoning_effort":false}}"#,
    );
    let cleared = ModelRegistry::new(&root).list().unwrap();
    let custom_after = cleared
        .iter()
        .find(|m| m.provider_id == "claude" && m.model_id == "claude-opus-5-6")
        .unwrap();
    assert_eq!(custom_after.capabilities.supports_reasoning_effort, Some(false));
    assert_eq!(custom_after.capabilities.supported_effort_levels, None);

    // Historical samples have their own extension fields, independent of the model.
    registry.edit(|doc| {
        for m in &mut doc.models {
            for sample in &mut m.samples {
                sample.capabilities.supported_effort_levels = None;
            }
        }
        Ok(())
    }).unwrap();
    let path = root.join(EXTENSIONS_FILE);
    let mut bytes = fs::read(&path).unwrap();
    assert!(serde_json::from_slice::<ModelExtensionsDocument>(&bytes).unwrap().models.is_empty());
    bytes.push(b' ');
    fs::write(&path, &bytes).unwrap();
    registry.ingest_discovered_models("codex", [("other", Capabilities::default())], fixed_now()).unwrap();
    assert_eq!(fs::read(path).unwrap(), bytes);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn rotation_binds_sample_efforts_to_record() {
    let root = storage::tests::temp_root("rotation");
    let reg = ModelRegistry::new(&root);
    reg.ingest_discovered_models("claude", [("test", Capabilities::default())], fixed_now()).unwrap();
    let observe = |n| Observation {
        input_tokens: Some(n),
        output_tokens: Some(1),
        capabilities: Capabilities {
            supported_effort_levels: Some(vec!["high".into()]),
            ..Default::default()
        },
        ..Default::default()
    };
    let reopen = |count| {
        let models = ModelRegistry::new(&root).list().unwrap();
        let expected = Some(vec![String::from("high")]);
        assert_eq!(models[0].capabilities.supported_effort_levels, expected);
        assert_eq!(models[0].samples.len(), count);
        for sample in &models[0].samples {
            assert_eq!(sample.capabilities.supported_effort_levels, expected);
        }
        models
    };
    reg.record("test", None, observe(11)).unwrap();
    reopen(1);
    reg.edit(|doc| {
        for n in 1..=31 {
            doc.models[0].observe(observe(n));
        }
        Ok(())
    }).unwrap();
    let before = reopen(32);
    let primary = root.join(FILE);
    let sidecar = root.join(EXTENSIONS_FILE);
    let old = fs::read(&primary).unwrap();
    let ext = fs::read(&sidecar).unwrap();
    reg.record("test", None, observe(33)).unwrap();
    let after = reopen(32);
    let new = fs::read(&primary).unwrap();
    let union = storage::model_sidecar::stage(&ext, &new, &fs::read(&sidecar).unwrap()).unwrap();
    fs::write(&sidecar, union).unwrap();
    assert_eq!(json!(reg.list().unwrap()), json!(after));
    fs::write(&primary, old).unwrap();
    assert_eq!(json!(reg.list().unwrap()), json!(before));
    fs::write(&sidecar, ext).unwrap();
    fs::write(&primary, new).unwrap();
    assert!(reg.list().unwrap()[0].samples.iter().all(|s| s.capabilities.supported_effort_levels.is_none()));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn both_stores_wait_for_other_handles() {
    let root = storage::tests::temp_root("model-contention");
    for name in ["model_registry.lock", "custom-providers.lock"] {
        let path = root.join(name);
        let (tx, rx) = std::sync::mpsc::sync_channel(0);
        let thread = std::thread::spawn(move || {
            let _guard = storage::store_lock(&path).unwrap();
            tx.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(100));
        });
        let start = std::time::Instant::now();
        rx.recv().unwrap();
        if name == "model_registry.lock" {
            ModelRegistry::new(&root).list().unwrap();
        } else {
            crate::provider_ingest::CustomProviderStore::new(&root).list().unwrap();
        }
        assert!(start.elapsed() >= std::time::Duration::from_millis(80));
        thread.join().unwrap();
    }
    let _ = fs::remove_dir_all(root);
}
