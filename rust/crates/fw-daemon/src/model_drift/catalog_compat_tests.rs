//! Regression tests for r7 review findings:
//! 1. Rollback compatibility of `model_drift_state.json` and `connectors.json`
//!    against frozen base `bb4a0497` schemas.
//! 2. Small-state budget fitting (zero overflow bloat) and post-50,000 novel
//!    signature observability (no Bloom saturation).
//! 3. Full `observed_efforts` sync across all retained entries after
//!    withdraw -> newer entry `E2` -> re-advertise.

use super::{
    CatalogDriftAckRequest, CatalogDriftEntry, CatalogDriftKind, CatalogObservation,
    ModelDriftStore,
    canary::CanaryBudget,
    catalog::{
        MAX_CATALOG_DRIFT_OVERFLOW_IDS, MAX_CATALOG_DRIFT_SEEN_IDS, SeenOverflowRing,
        fit_catalog_drift_within_budget,
    },
    catalog_store::{
        CATALOG_DRIFT_SCHEMA_VERSION, CatalogDriftFile, MAX_CATALOG_DRIFT_FILE_BYTES,
    },
    config::DriftConfigPatch,
    store::{HistoryEvent, ModelEntry},
    telemetry::TurnOutcome,
};
use crate::{
    http::{BearerToken, Snapshot, route_with_modular_choices},
    modular_choices::ModularChoicesStore,
    storage::tests::temp_root,
};
use chrono::{DateTime, Duration, TimeZone, Utc};
use fw_core::catalog_drift_state::parse_catalog_drift_file;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

fn fixed_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 21, 10, 0, 0).unwrap()
}

/// Frozen base `bb4a0497` `DriftConfig` schema (`#[serde(deny_unknown_fields)]`).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct FrozenBaseDriftConfig {
    enabled: bool,
    canaries_enabled: bool,
    canary_cooldown_secs: u64,
    max_canaries_per_day: u32,
    degraded_enter_health: f64,
    degraded_exit_health: f64,
    throttled_enter_error_rate: f64,
    throttled_exit_error_rate: f64,
    recovery_confirm_samples: u32,
    min_state_dwell_secs: u64,
}

/// Frozen base `bb4a0497` `DriftFile` schema (`#[serde(deny_unknown_fields)]`).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct FrozenBaseDriftFile {
    schema_version: u8,
    updated_at_ms: i64,
    config: FrozenBaseDriftConfig,
    canary_tokens_spent_total: u64,
    models: BTreeMap<String, ModelEntry>,
    #[serde(default)]
    canary_budgets: BTreeMap<String, CanaryBudget>,
    history: Vec<HistoryEvent>,
}

/// Frozen base `bb4a0497` strict 11-field `connectors.json` validator.
fn frozen_base_connectors_doc_valid(doc: &Value) -> bool {
    const BASE_FIELD_COUNT: usize = 11;
    let Some(root) = doc.as_object() else {
        return false;
    };
    if root.len() != 1 {
        return false;
    }
    let Some(items) = root.get("connectors").and_then(Value::as_array) else {
        return false;
    };
    items.iter().all(|item| {
        item.as_object().is_some_and(|obj| {
            obj.len() == BASE_FIELD_COUNT
                && !obj.contains_key("events")
                && [
                    "id",
                    "providerId",
                    "kind",
                    "builtin",
                    "label",
                    "enabled",
                    "requireHumanApproval",
                    "redactPayloads",
                    "credentialEnv",
                    "target",
                    "endpointUrl",
                ]
                .iter()
                .all(|k| obj.contains_key(*k))
        })
    })
}

fn unknown_model(i: usize) -> CatalogObservation {
    CatalogObservation {
        provider: "claudeAgent".into(),
        model_id: format!("claude-opus-7-{i}"),
        observed_efforts: vec!["high".into()],
        observed_options: vec!["effort".into()],
    }
}

#[test]
fn downgrade_compatibility_with_frozen_base_bb4a0497_across_all_states() {
    let now = fixed_now();
    let now_ms = now.timestamp_millis();

    // 1. Empty / minimal written state (base config patch only, no catalog drift).
    let dir_empty = temp_root("downgrade_empty");
    let store_empty = ModelDriftStore::new(&dir_empty);
    store_empty
        .patch_config(
            &DriftConfigPatch {
                enabled: Some(true),
                ..DriftConfigPatch::default()
            },
            now_ms,
        )
        .unwrap();
    let raw_empty = std::fs::read(store_empty.path()).unwrap();
    let _: FrozenBaseDriftFile =
        serde_json::from_slice(&raw_empty).expect("empty state must deserialize under base");
    assert!(
        !store_empty.catalog_path().exists(),
        "base-only config patch must not needlessly create catalog sidecar"
    );

    // 2. Populated telemetry + catalog drift entries + acked entries + webhook enabled.
    let dir_pop = temp_root("downgrade_populated_webhook");
    let store_pop = ModelDriftStore::new(&dir_pop);
    store_pop
        .patch_config(
            &DriftConfigPatch {
                enabled: Some(true),
                catalog_drift_webhook_url: Some("http://127.0.0.1:18777/hook".into()),
                ..DriftConfigPatch::default()
            },
            now_ms,
        )
        .unwrap();
    store_pop
        .record_outcome(
            &TurnOutcome {
                provider: "anthropic".into(),
                model: "claude-sonnet-4".into(),
                ttft_ms: Some(250.0),
                http_status: Some(200),
                ..TurnOutcome::default()
            },
            now_ms + 1000,
        )
        .unwrap();
    let recorded = store_pop
        .observe_catalog_models(&[unknown_model(1), unknown_model(2)], now, None)
        .unwrap();
    assert_eq!(recorded.len(), 2);
    store_pop
        .acknowledge_catalog_drift(
            &CatalogDriftAckRequest {
                id: Some(recorded[0].id.clone()),
                actor: Some("operator".into()),
                ..CatalogDriftAckRequest::default()
            },
            now + Duration::seconds(5),
        )
        .unwrap();

    let raw_pop = std::fs::read(store_pop.path()).unwrap();
    let parsed_base: FrozenBaseDriftFile =
        serde_json::from_slice(&raw_pop).expect("populated+webhook state must match base DriftFile");
    assert!(parsed_base.config.enabled);
    assert_eq!(parsed_base.models.len(), 1);

    let sidecar_bytes = std::fs::read(store_pop.catalog_path()).unwrap();
    let sidecar = parse_catalog_drift_file(&sidecar_bytes).expect("sidecar must parse cleanly");
    assert_eq!(
        sidecar.catalog_drift_webhook_url.as_deref(),
        Some("http://127.0.0.1:18777/hook")
    );
    assert_eq!(sidecar.catalog_drift.len(), 2);

    // 3. Overflow state (>4,096 signatures so `catalog_drift_seen_overflow` is populated).
    let dir_ovf = temp_root("downgrade_overflow");
    let store_ovf = ModelDriftStore::new(&dir_ovf);
    store_ovf
        .patch_config(
            &DriftConfigPatch {
                enabled: Some(true),
                catalog_drift_webhook_url: Some("http://127.0.0.1:18778/ovf".into()),
                ..DriftConfigPatch::default()
            },
            now_ms,
        )
        .unwrap();
    let over_batch: Vec<CatalogObservation> =
        (0..=(MAX_CATALOG_DRIFT_SEEN_IDS + 5)).map(unknown_model).collect();
    store_ovf
        .observe_catalog_models(&over_batch, now, None)
        .unwrap();
    let raw_ovf_base = std::fs::read(store_ovf.path()).unwrap();
    let _: FrozenBaseDriftFile = serde_json::from_slice(&raw_ovf_base)
        .expect("overflow state must keep model_drift_state.json base-compatible");
    let sidecar_ovf =
        parse_catalog_drift_file(&std::fs::read(store_ovf.catalog_path()).unwrap()).unwrap();
    assert!(sidecar_ovf.catalog_drift_seen_overflow.is_some());

    // 4. Connector `events` opt-ins written via PUT /v1/connectors keep connectors.json 11-field base-compatible.
    let dir_conn = temp_root("downgrade_connectors");
    let token = BearerToken::new(TOKEN).unwrap();
    let status = json!({"snapshot_at": "2026-12-21T10:00:00Z"});
    let providers = json!({});
    let snap = Snapshot {
        status: &status,
        providers: &providers,
    };
    let choices = ModularChoicesStore::new(&dir_conn);
    let payload = serde_json::to_vec(&json!({
        "connectors": [{
            "id": "drift-opted-in",
            "providerId": "generic_webhook",
            "kind": "notification_sink",
            "builtin": false,
            "label": "Catalog Drift Hook",
            "enabled": true,
            "requireHumanApproval": false,
            "redactPayloads": true,
            "events": ["gate.failed", "model_catalog_drift"],
            "credentialEnv": "HOOK_TOKEN",
            "target": "ops",
            "endpointUrl": "http://127.0.0.1:18903/drift"
        }]
    }))
    .unwrap();
    let mut raw_put = format!(
        "PUT /v1/connectors HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        payload.len()
    )
    .into_bytes();
    raw_put.extend_from_slice(&payload);
    let put_resp = route_with_modular_choices(&raw_put, &snap, Some(&choices), Some(&token), now);
    assert_eq!(put_resp.status, 200);

    let on_disk_connectors: Value =
        serde_json::from_slice(&std::fs::read(dir_conn.join("connectors.json")).unwrap()).unwrap();
    assert!(
        frozen_base_connectors_doc_valid(&on_disk_connectors),
        "connectors.json on disk must conform strictly to base 11-field schema: {on_disk_connectors}"
    );
    let sidecar_conn = parse_catalog_drift_file(
        &std::fs::read(ModelDriftStore::new(&dir_conn).catalog_path()).unwrap(),
    )
    .unwrap();
    assert_eq!(
        sidecar_conn.connector_events.get("drift-opted-in"),
        Some(&vec![
            "gate.failed".to_owned(),
            "model_catalog_drift".to_owned(),
        ])
    );
}

#[test]
fn small_state_budget_fitting_shrinks_without_overflow_bloat() {
    let now = fixed_now();
    let now_ms = now.timestamp_millis();
    let long_efforts: Vec<String> = (0..16)
        .map(|i| format!("effort-tier-{i:02}-abcdefghijklmnopq"))
        .collect();
    let long_options: Vec<String> = (0..32)
        .map(|i| format!("option_key_{i:02}_0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJ"))
        .collect();

    // Create a file exceeding 1 MiB using large entries and a SMALL `seen_ids`
    // list (only 4 IDs). Evicting entries or fitting within budget must NEVER
    // allocate a +32 KiB overflow blob or increase serialized size.
    let mut file = CatalogDriftFile {
        schema_version: CATALOG_DRIFT_SCHEMA_VERSION,
        updated_at_ms: now_ms,
        ..CatalogDriftFile::default()
    };
    for i in 0..320usize {
        let id = format!("mcd-{i:016x}");
        let sig = format!("{i:016x}");
        file.catalog_drift.push(CatalogDriftEntry {
            id,
            provider: "provider_with_a_very_long_name_for_budget_testing_0123456789".into(),
            model_id: format!(
                "claude-opus-9-budget-model-{i:04}-0123456789abcdefghijklmnopqrstuvwxyz"
            ),
            option_signature: sig,
            kind: CatalogDriftKind::NewModel,
            observed_efforts: long_efforts.clone(),
            missing_efforts: long_efforts.clone(),
            new_options: long_options.clone(),
            detected_at: now.to_rfc3339(),
            detected_at_ms: now_ms + i as i64,
            acknowledged: i < 120,
            acknowledged_at: None,
            acknowledged_by: None,
        });
    }
    // Seed only 3 exact `seen_ids` (small state).
    file.catalog_drift_seen_ids = vec![
        format!("mcd-{:016x}", 0usize),
        format!("mcd-{:016x}", 1usize),
        format!("mcd-{:016x}", 2usize),
    ];

    let before_len = serde_json::to_vec(&file).unwrap().len();
    assert!(
        before_len > MAX_CATALOG_DRIFT_FILE_BYTES,
        "test fixture must exceed 1 MiB before fitting ({before_len} bytes)"
    );

    let mut overflow = SeenOverflowRing::default();
    fit_catalog_drift_within_budget(&mut file, now_ms, &mut overflow);

    let after_len = serde_json::to_vec(&file).unwrap().len();
    assert!(
        after_len <= MAX_CATALOG_DRIFT_FILE_BYTES,
        "fitted file ({after_len}) must be <= MAX_CATALOG_DRIFT_FILE_BYTES"
    );
    assert!(after_len < before_len);
    assert!(
        file.catalog_drift_seen_overflow.is_none(),
        "small seen_ids state must NOT allocate overflow bloat"
    );
    assert!(overflow.is_empty());
}

#[test]
fn post_50000_capacity_novel_signatures_remain_observable() {
    // 1. Unit test SeenOverflowRing far past 50,000 distinct signatures (where a
    //    fixed 16 KiB Bloom filter saturates and suppresses genuinely new alerts).
    let mut ring = SeenOverflowRing::default();
    for i in 0..55_000u64 {
        ring.insert(&format!("mcd-{i:016x}"));
    }
    assert_eq!(ring.len(), MAX_CATALOG_DRIFT_OVERFLOW_IDS);

    // Every single novel signature past 55,000 must remain 100% observable (zero false positives).
    for i in 55_000..56_000u64 {
        let novel = format!("mcd-{i:016x}");
        assert!(
            !ring.contains(&novel),
            "novel signature {novel} must never be falsely suppressed after 55,000 insertions"
        );
    }
    // Most recent MAX_CATALOG_DRIFT_OVERFLOW_IDS remain accurately deduplicated.
    for i in (55_000 - MAX_CATALOG_DRIFT_OVERFLOW_IDS as u64)..55_000u64 {
        assert!(ring.contains(&format!("mcd-{i:016x}")));
    }

    // Encoded overflow round-trips cleanly through shared validator within budget.
    let encoded = ring.to_hex().expect("non-empty overflow");
    let decoded = SeenOverflowRing::from_hex(Some(&encoded)).unwrap();
    assert_eq!(decoded.len(), MAX_CATALOG_DRIFT_OVERFLOW_IDS);
    assert!(!decoded.contains(&format!("mcd-{:016x}", 99_999u64)));

    // 2. End-to-end store check: even with full seen_ids (4,096) AND full
    //    seen_overflow (16,384) persisted on disk, novel observations still alert.
    let dir = temp_root("catalog_post_capacity_novel");
    let store = ModelDriftStore::new(&dir);
    let now = fixed_now();
    let full_file = CatalogDriftFile {
        schema_version: CATALOG_DRIFT_SCHEMA_VERSION,
        updated_at_ms: now.timestamp_millis(),
        catalog_drift: Vec::new(),
        catalog_drift_seen_ids: (0..MAX_CATALOG_DRIFT_SEEN_IDS as u64)
            .map(|i| format!("mcd-{:016x}", 100_000 + i))
            .collect(),
        catalog_drift_seen_overflow: Some(encoded),
        catalog_drift_snapshot_digests: Vec::new(),
        catalog_drift_webhook_url: None,
        connector_events: BTreeMap::new(),
    };
    let bytes = serde_json::to_vec(&full_file).unwrap();
    assert!(bytes.len() <= MAX_CATALOG_DRIFT_FILE_BYTES);
    std::fs::write(store.catalog_path(), &bytes).unwrap();

    let novel_obs = vec![CatalogObservation {
        provider: "codex".into(),
        model_id: "gpt-7.1-post-50k-novel".into(),
        observed_efforts: vec!["high".into(), "ultracode".into()],
        observed_options: vec!["reasoningEffort".into()],
    }];
    let recorded = store.observe_catalog_models(&novel_obs, now, None).unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].model_id, "gpt-7.1-post-50k-novel");
}

#[test]
fn withdraw_newer_entry_then_readvertise_updates_all_retained_entries() {
    let dir = temp_root("catalog_readvertise_all_entries");
    let store = ModelDriftStore::new(&dir);
    let t1 = fixed_now();
    let t2 = t1 + Duration::seconds(30);
    let t3 = t1 + Duration::seconds(60);

    // T1: Observe new model with `hyperthink` -> creates entry E1.
    let first = store
        .observe_catalog_models(
            &[CatalogObservation {
                provider: "antigravity".into(),
                model_id: "gemini-5-neon".into(),
                observed_efforts: vec!["high".into(), "hyperthink".into()],
                observed_options: vec!["thought_level".into()],
            }],
            t1,
            None,
        )
        .unwrap();
    assert_eq!(first.len(), 1);
    let e1_id = first[0].id.clone();

    // T2: Withdraw `hyperthink` -> creates newer entry E2 and prunes E1.
    let second = store
        .observe_catalog_models(
            &[CatalogObservation {
                provider: "antigravity".into(),
                model_id: "gemini-5-neon".into(),
                observed_efforts: vec!["high".into()],
                observed_options: vec!["thought_level".into()],
            }],
            t2,
            None,
        )
        .unwrap();
    assert_eq!(second.len(), 1);
    let e2_id = second[0].id.clone();
    assert_ne!(e1_id, e2_id);

    let after_withdraw = store.load_catalog_drift().unwrap();
    assert_eq!(after_withdraw.catalog_drift.len(), 2);
    for entry in &after_withdraw.catalog_drift {
        assert_eq!(entry.observed_efforts, vec!["high".to_owned()]);
    }

    // T3: Re-advertise `hyperthink` (matches E1's already-seen signature, so no E3).
    // ALL retained entries (both older E1 and newer E2) must be updated to
    // `["high", "hyperthink"]` so CLI discovery reading the latest entry sees it.
    let third = store
        .observe_catalog_models(
            &[CatalogObservation {
                provider: "antigravity".into(),
                model_id: "gemini-5-neon".into(),
                observed_efforts: vec!["high".into(), "hyperthink".into()],
                observed_options: vec!["thought_level".into()],
            }],
            t3,
            None,
        )
        .unwrap();
    assert!(third.is_empty(), "re-advertising E1's seen signature must not re-alert");

    let after_readvertise = store.load_catalog_drift().unwrap();
    assert_eq!(after_readvertise.catalog_drift.len(), 2);
    for entry in &after_readvertise.catalog_drift {
        assert_eq!(
            entry.observed_efforts,
            vec!["high".to_owned(), "hyperthink".to_owned()],
            "entry {} must reflect live re-advertised efforts",
            entry.id
        );
    }
}
