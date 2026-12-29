//! Regression tests for >256-model catalog drift deduplication/retention
//! (including acknowledgment preservation) and `/v1/connectors` -> webhook opt-in.

use super::{
    CatalogDriftAckRequest, CatalogDriftEntry, CatalogDriftHook, CatalogDriftKind,
    CatalogObservation, DriftError, ModelDriftStore,
    catalog::{
        MAX_CATALOG_DRIFT_ENTRIES, MAX_CATALOG_DRIFT_SEEN_IDS, compute_option_signature,
        evaluate_observation,
    },
    store::MAX_DRIFT_FILE_BYTES,
};
use crate::{
    http::{BearerToken, Snapshot, route_with_modular_choices},
    modular_choices::ModularChoicesStore,
    provider_ingest::{
        IngestTransportError, ProviderIngestTransport, TransportRequest, TransportResponse,
    },
    sse::{EventBus, RecvOutcome},
    storage::tests::temp_root,
};
use chrono::{DateTime, Duration, TimeZone, Utc};
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

fn fixed_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 21, 10, 0, 0).unwrap()
}

struct CountingHook {
    entries: Mutex<Vec<CatalogDriftEntry>>,
}

impl CountingHook {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            entries: Mutex::new(Vec::new()),
        })
    }

    fn len(&self) -> usize {
        self.entries.lock().unwrap().len()
    }
}

impl CatalogDriftHook for CountingHook {
    fn notify(&self, entry: &CatalogDriftEntry) {
        self.entries.lock().unwrap().push(entry.clone());
    }
}

struct RecordingTransport {
    urls: Mutex<Vec<String>>,
    calls: AtomicUsize,
}

impl RecordingTransport {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            urls: Mutex::new(Vec::new()),
            calls: AtomicUsize::new(0),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn urls(&self) -> Vec<String> {
        self.urls.lock().unwrap().clone()
    }
}

impl ProviderIngestTransport for RecordingTransport {
    fn execute(
        &self,
        request: &TransportRequest,
    ) -> Result<TransportResponse, IngestTransportError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.urls.lock().unwrap().push(request.url.clone());
        Ok(TransportResponse {
            status: 200,
            body: b"{\"ok\":true}".to_vec(),
            ttft_ms: 1.0,
            total_ms: 2.0,
        })
    }
}

fn unknown_model(i: usize) -> CatalogObservation {
    CatalogObservation {
        provider: "claudeAgent".into(),
        model_id: format!("claude-opus-6-{i}"),
        observed_efforts: vec!["high".into()],
        observed_options: vec!["effort".into()],
    }
}

#[test]
fn large_catalog_replay_over_256_models_evicts_acked_first_and_never_retriggers() {
    let dir = temp_root("catalog_drift_over_256");
    let hook = CountingHook::new();
    let store = ModelDriftStore::new(&dir).with_catalog_hook(hook.clone());
    let bus = EventBus::new();
    let now = fixed_now();

    // Seed an initial batch of 256 distinct unknown models so the table is full.
    let initial: Vec<CatalogObservation> = (0..MAX_CATALOG_DRIFT_ENTRIES)
        .map(unknown_model)
        .collect();
    let first = store
        .observe_catalog_models(&initial, now, Some(&bus))
        .unwrap();
    assert_eq!(first.len(), MAX_CATALOG_DRIFT_ENTRIES);
    assert_eq!(hook.len(), MAX_CATALOG_DRIFT_ENTRIES);

    // Subscribe after the initial 256-model burst (which exceeds the 64-event
    // per-subscriber queue cap) to verify exact SSE emission on expansion and replay.
    let mut sub = bus.subscribe(None).unwrap();

    // Acknowledge 3 entries; when new models arrive, acknowledged entries must
    // be evicted BEFORE any unacknowledged drift alert is dropped.
    let acked_ids: Vec<String> = first.iter().take(3).map(|e| e.id.clone()).collect();
    let unacked_ids: Vec<String> = first.iter().skip(3).map(|e| e.id.clone()).collect();
    for id in &acked_ids {
        let res = store
            .acknowledge_catalog_drift(
                &CatalogDriftAckRequest {
                    id: Some(id.clone()),
                    actor: Some("operator".into()),
                    ..CatalogDriftAckRequest::default()
                },
                now + Duration::seconds(5),
            )
            .unwrap();
        assert_eq!(res.acknowledged_count, 1);
    }

    // Add 2 brand-new models (fewer than the 3 acknowledged entries): 2 of the
    // acknowledged entries must be evicted and ZERO unacknowledged entries dropped.
    let expanded_two: Vec<CatalogObservation> = (0..(MAX_CATALOG_DRIFT_ENTRIES + 2))
        .map(unknown_model)
        .collect();
    let second = store
        .observe_catalog_models(&expanded_two, now + Duration::seconds(20), Some(&bus))
        .unwrap();
    assert_eq!(second.len(), 2);
    let persisted_two = store.load_catalog_drift().unwrap();
    assert_eq!(persisted_two.catalog_drift.len(), MAX_CATALOG_DRIFT_ENTRIES);
    assert_eq!(
        persisted_two
            .catalog_drift
            .iter()
            .filter(|e| e.acknowledged)
            .count(),
        1,
        "2 acknowledged entries must have been evicted first"
    );
    for id in &unacked_ids {
        assert!(
            persisted_two.catalog_drift.iter().any(|e| &e.id == id),
            "unacknowledged entry {id} must never be dropped while acknowledged entries remain"
        );
    }

    // Add 2 more new models (total +4): evicts the last acknowledged entry and
    // only then the oldest unacknowledged entry.
    let expanded: Vec<CatalogObservation> = (0..(MAX_CATALOG_DRIFT_ENTRIES + 4))
        .map(unknown_model)
        .collect();
    let second_more = store
        .observe_catalog_models(&expanded, now + Duration::seconds(30), Some(&bus))
        .unwrap();
    assert_eq!(second_more.len(), 2);
    assert_eq!(hook.len(), MAX_CATALOG_DRIFT_ENTRIES + 4);
    let mut second_sse = 0usize;
    while matches!(sub.try_recv(), Some(RecvOutcome::Event(_))) {
        second_sse += 1;
    }
    assert_eq!(second_sse, 4);

    let persisted = store.load_catalog_drift().unwrap();
    assert_eq!(persisted.catalog_drift.len(), MAX_CATALOG_DRIFT_ENTRIES);
    assert_eq!(
        persisted
            .catalog_drift
            .iter()
            .filter(|e| e.acknowledged)
            .count(),
        0,
        "all acknowledged entries must be evicted before dropping any unacknowledged entry"
    );

    // Replaying the exact same >256-model ordered catalog multiple times must NOT
    // re-trigger duplicate alerts, SSE events, or hook notifications even though
    // the acknowledged entries were evicted from `catalog_drift`.
    for step in 1..=3 {
        let replay = store
            .observe_catalog_models(
                &expanded,
                now + Duration::seconds(30 + step * 15),
                Some(&bus),
            )
            .unwrap();
        assert!(replay.is_empty(), "replay #{step} must emit 0 alerts");
        assert!(sub.try_recv().is_none(), "replay #{step} must emit 0 SSE");
    }
    assert_eq!(hook.len(), MAX_CATALOG_DRIFT_ENTRIES + 4);

    // Even when every single retained entry is acknowledged and a 261st model
    // rotates out an acknowledged record, replaying all 261 models stays silent.
    store
        .acknowledge_catalog_drift(
            &CatalogDriftAckRequest {
                all: true,
                actor: Some("operator".into()),
                ..CatalogDriftAckRequest::default()
            },
            now + Duration::seconds(120),
        )
        .unwrap();
    let mut with_extra = expanded;
    with_extra.push(unknown_model(MAX_CATALOG_DRIFT_ENTRIES + 4));
    let third = store
        .observe_catalog_models(&with_extra, now + Duration::seconds(150), Some(&bus))
        .unwrap();
    assert_eq!(third.len(), 1);
    let replay_after_all_ack = store
        .observe_catalog_models(&with_extra, now + Duration::seconds(180), Some(&bus))
        .unwrap();
    assert!(replay_after_all_ack.is_empty());
    assert_eq!(hook.len(), MAX_CATALOG_DRIFT_ENTRIES + 5);
}

#[test]
fn settings_api_persists_connector_events_and_webhook_delivers_only_to_opted_in() {
    let dir = temp_root("catalog_drift_connectors_api");
    let token = BearerToken::new(TOKEN).unwrap();
    let status = json!({"snapshot_at": "2026-12-21T10:00:00Z"});
    let providers = json!({});
    let snap = Snapshot {
        status: &status,
        providers: &providers,
    };
    let choices = ModularChoicesStore::new(&dir);
    let now = fixed_now();

    let payload = serde_json::to_vec(&json!({
        "connectors": [
            {
                "id": "legacy-no-events",
                "providerId": "generic_webhook",
                "kind": "notification_sink",
                "builtin": false,
                "label": "Legacy Hook",
                "enabled": true,
                "requireHumanApproval": false,
                "redactPayloads": true,
                "credentialEnv": "HOOK_TOKEN",
                "target": "ops",
                "endpointUrl": "http://127.0.0.1:18901/legacy"
            },
            {
                "id": "other-events-only",
                "providerId": "generic_webhook",
                "kind": "notification_sink",
                "builtin": false,
                "label": "Gate Hook",
                "enabled": true,
                "requireHumanApproval": false,
                "redactPayloads": true,
                "events": ["gate.failed"],
                "credentialEnv": "HOOK_TOKEN",
                "target": "ops",
                "endpointUrl": "http://127.0.0.1:18902/gate"
            },
            {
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
            }
        ]
    }))
    .unwrap();

    let mut raw = format!(
        "PUT /v1/connectors HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        payload.len()
    )
    .into_bytes();
    raw.extend_from_slice(&payload);

    let put_resp = route_with_modular_choices(&raw, &snap, Some(&choices), Some(&token), now);
    assert_eq!(put_resp.status, 200);
    let body: Value = serde_json::from_slice(&put_resp.body).unwrap();
    assert_eq!(
        body["connectors"][2]["events"],
        json!(["gate.failed", "model_catalog_drift"])
    );

    let transport = RecordingTransport::new();
    let store = ModelDriftStore::new(&dir).with_webhook_transport(transport.clone());
    let recorded = store
        .observe_catalog_models(&[unknown_model(999)], now, None)
        .unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(transport.calls(), 1);
    assert_eq!(
        transport.urls(),
        vec!["http://127.0.0.1:18903/drift".to_owned()]
    );
}

#[test]
fn snapshot_aware_dedup_prevents_replay_churn_beyond_4096_signatures() {
    let dir = temp_root("catalog_drift_over_4096");
    let hook = CountingHook::new();
    let store = ModelDriftStore::new(&dir).with_catalog_hook(hook.clone());
    let bus = EventBus::new();
    let now = fixed_now();

    let count = MAX_CATALOG_DRIFT_SEEN_IDS + 1;
    let observations: Vec<CatalogObservation> = (0..count).map(unknown_model).collect();

    // First pass records all 4,097 novel signatures and persists the snapshot digest.
    let first = store
        .observe_catalog_models(&observations, now, Some(&bus))
        .unwrap();
    assert_eq!(first.len(), count);
    assert_eq!(hook.len(), count);

    let persisted = store.load_catalog_drift().unwrap();
    assert_eq!(persisted.catalog_drift.len(), MAX_CATALOG_DRIFT_ENTRIES);
    assert_eq!(persisted.catalog_drift_seen_ids.len(), MAX_CATALOG_DRIFT_SEEN_IDS);
    assert_eq!(persisted.catalog_drift_snapshot_digests.len(), 1);

    let mut sub = bus.subscribe(None).unwrap();

    // Second identical pass must short-circuit with 0 new drift notifications,
    // 0 SSE events, and 0 hook calls.
    let second = store
        .observe_catalog_models(&observations, now + Duration::seconds(30), Some(&bus))
        .unwrap();
    assert!(second.is_empty(), "identical 4,097-model replay must emit 0 alerts");
    assert!(sub.try_recv().is_none());
    assert_eq!(hook.len(), count);

    // Order-independent identical replay also short-circuits cleanly.
    let mut reversed = observations.clone();
    reversed.reverse();
    let second_reversed = store
        .observe_catalog_models(&reversed, now + Duration::seconds(45), Some(&bus))
        .unwrap();
    assert!(second_reversed.is_empty());
    assert!(sub.try_recv().is_none());
    assert_eq!(hook.len(), count);

    // Adding a genuinely new 4,098th model must emit EXACTLY 1 alert (zero
    // false re-alert on model 0 evicted past MAX_CATALOG_DRIFT_SEEN_IDS).
    let mut expanded = observations;
    expanded.push(unknown_model(count));
    let third = store
        .observe_catalog_models(&expanded, now + Duration::seconds(60), Some(&bus))
        .unwrap();
    assert_eq!(third.len(), 1);
    assert_eq!(third[0].model_id, format!("claude-opus-6-{count}"));

    // Expanding far beyond 4,096 (5,000 -> 5,001), shrinking, or polling a
    // single evicted model must never silently lose membership or re-alert.
    let five_k: Vec<CatalogObservation> = (0..5000).map(unknown_model).collect();
    let batch_5k = store
        .observe_catalog_models(&five_k, now + Duration::seconds(75), Some(&bus))
        .unwrap();
    assert_eq!(batch_5k.len(), 5000 - (count + 1));

    let mut five_k_plus_one = five_k.clone();
    five_k_plus_one.push(unknown_model(5000));
    let one_new = store
        .observe_catalog_models(&five_k_plus_one, now + Duration::seconds(85), Some(&bus))
        .unwrap();
    assert_eq!(one_new.len(), 1);
    assert_eq!(one_new[0].model_id, "claude-opus-6-5000");

    let shrunk = store
        .observe_catalog_models(&five_k[..4999], now + Duration::seconds(90), Some(&bus))
        .unwrap();
    assert!(shrunk.is_empty(), "shrinking >4096 catalog must emit 0 alerts");

    let evicted_single = store
        .observe_catalog_models(&[unknown_model(0)], now + Duration::seconds(95), Some(&bus))
        .unwrap();
    assert!(evicted_single.is_empty(), "evicted >4096 ID must remain seen");

    // Replaying the expanded 5,001-model snapshot again emits 0 new alerts.
    let hook_after_expand = hook.len();
    let mut sub = bus.subscribe(None).unwrap();
    let fourth = store
        .observe_catalog_models(&five_k_plus_one, now + Duration::seconds(105), Some(&bus))
        .unwrap();
    assert!(fourth.is_empty());
    assert!(sub.try_recv().is_none());
    assert_eq!(hook.len(), hook_after_expand);

    // Corrupting a persisted snapshot digest or overflow ring fails closed.
    let state_path = store.catalog_path();
    let orig_bytes = std::fs::read(&state_path).unwrap();
    let mut raw: Value = serde_json::from_slice(&orig_bytes).unwrap();
    raw["catalog_drift_snapshot_digests"] = json!(["not-a-sha256"]);
    std::fs::write(&state_path, serde_json::to_vec(&raw).unwrap()).unwrap();
    assert_eq!(store.load_catalog_drift(), Err(DriftError::StoreUnavailable));

    let mut raw_overflow: Value = serde_json::from_slice(&orig_bytes).unwrap();
    raw_overflow["catalog_drift_seen_overflow"] = json!("deadbeef");
    std::fs::write(&state_path, serde_json::to_vec(&raw_overflow).unwrap()).unwrap();
    assert_eq!(store.load_catalog_drift(), Err(DriftError::StoreUnavailable));
}

#[test]
fn option_signature_and_diff_do_not_truncate_before_hashing() {
    let base_efforts: Vec<String> = (1..=16).map(|i| format!("a{i:02}")).collect();
    let mut efforts_a = base_efforts.clone();
    efforts_a.push("z-alpha".into());
    let mut efforts_b = base_efforts.clone();
    efforts_b.push("z-beta".into());

    let sig_base = compute_option_signature(&base_efforts, &[]);
    let sig_a = compute_option_signature(&efforts_a, &[]);
    let sig_b = compute_option_signature(&efforts_b, &[]);
    assert_ne!(sig_base, sig_a);
    assert_ne!(sig_a, sig_b);

    let base_options: Vec<String> = (1..=32).map(|i| format!("opt_{i:02}")).collect();
    let mut opts_a = base_options.clone();
    opts_a.push("z_opt_a".into());
    let mut opts_b = base_options.clone();
    opts_b.push("z_opt_b".into());
    assert_ne!(
        compute_option_signature(&[], &base_options),
        compute_option_signature(&[], &opts_a)
    );
    assert_ne!(
        compute_option_signature(&[], &opts_a),
        compute_option_signature(&[], &opts_b)
    );

    // Known static model with 16+ efforts/32+ options still detects 17th effort / 33rd option drift.
    let mut known_opts = vec!["reasoningEffort".to_owned(), "effort".to_owned()];
    for i in 1..=31 {
        known_opts.push(format!("a_opt_{i:02}"));
    }
    known_opts.push("z_new_opt".to_owned());
    let entry = evaluate_observation(
        &CatalogObservation {
            provider: "codex".into(),
            model_id: "gpt-6.3-astra".into(),
            observed_efforts: efforts_a,
            observed_options: known_opts,
        },
        fixed_now(),
    )
    .expect("17th effort and 33rd option must still trigger schema_changed");
    assert_eq!(entry.kind, CatalogDriftKind::SchemaChanged);
    assert_eq!(entry.option_signature.len(), 16);
}

#[test]
fn stale_withdrawn_efforts_are_pruned_and_re_added_accurately() {
    let dir = temp_root("catalog_drift_withdrawn_efforts");
    let store = ModelDriftStore::new(&dir);
    let now = fixed_now();

    // Known static model temporarily advertises `ultracode`, then withdraws it back to baseline.
    let first = store
        .observe_catalog_models(
            &[
                CatalogObservation {
                    provider: "codex".into(),
                    model_id: "gpt-6.3-astra".into(),
                    observed_efforts: vec!["high".into(), "ultra".into(), "ultracode".into()],
                    observed_options: vec!["reasoningEffort".into()],
                },
                CatalogObservation {
                    provider: "claudeAgent".into(),
                    model_id: "claude-opus-future".into(),
                    observed_efforts: vec!["high".into(), "hyperthink".into()],
                    observed_options: vec!["effort".into()],
                },
            ],
            now,
            None,
        )
        .unwrap();
    assert_eq!(first.len(), 2);

    // Withdraw `ultracode` from known model (no new drift candidates!) and `hyperthink` from new model.
    let after_withdraw_known = store
        .observe_catalog_models(
            &[CatalogObservation {
                provider: "codex".into(),
                model_id: "gpt-6.3-astra".into(),
                observed_efforts: vec!["high".into(), "ultra".into()],
                observed_options: vec!["reasoningEffort".into()],
            }],
            now + Duration::seconds(15),
            None,
        )
        .unwrap();
    assert!(after_withdraw_known.is_empty());
    let persisted = store.load_catalog_drift().unwrap();
    let astra = persisted
        .catalog_drift
        .iter()
        .find(|e| e.model_id == "gpt-6.3-astra")
        .unwrap();
    assert!(!astra.observed_efforts.iter().any(|e| e == "ultracode"));

    // Withdraw `hyperthink` from new model: older entry must also lose stale `hyperthink`.
    let after_withdraw_new = store
        .observe_catalog_models(
            &[CatalogObservation {
                provider: "claudeAgent".into(),
                model_id: "claude-opus-future".into(),
                observed_efforts: vec!["high".into()],
                observed_options: vec!["effort".into()],
            }],
            now + Duration::seconds(30),
            None,
        )
        .unwrap();
    assert_eq!(after_withdraw_new.len(), 1);
    let persisted = store.load_catalog_drift().unwrap();
    for entry in persisted
        .catalog_drift
        .iter()
        .filter(|e| e.model_id == "claude-opus-future")
    {
        assert!(
            !entry.observed_efforts.iter().any(|e| e == "hyperthink"),
            "withdrawn effort must be pruned from all persisted entries for that model"
        );
    }

    // Re-advertising `ultracode` restores `observed_efforts` on the matching signature entry.
    let _ = store
        .observe_catalog_models(
            &[CatalogObservation {
                provider: "codex".into(),
                model_id: "gpt-6.3-astra".into(),
                observed_efforts: vec!["high".into(), "ultra".into(), "ultracode".into()],
                observed_options: vec!["reasoningEffort".into()],
            }],
            now + Duration::seconds(45),
            None,
        )
        .unwrap();
    let persisted = store.load_catalog_drift().unwrap();
    let astra = persisted
        .catalog_drift
        .iter()
        .find(|e| e.model_id == "gpt-6.3-astra")
        .unwrap();
    assert!(astra.observed_efforts.iter().any(|e| e == "ultracode"));
}

fn large_catalog_batch() -> Vec<CatalogObservation> {
    // Build 256 maximally-sized catalog drift entries (16 long efforts + 32 long options each)
    // that would naively exceed MAX_DRIFT_FILE_BYTES (1 MiB) when serialized alongside seen_ids.
    let long_efforts: Vec<String> = (0..16)
        .map(|i| format!("effort-tier-{i:02}-abcdefghijklmnopq"))
        .collect();
    let long_options: Vec<String> = (0..32)
        .map(|i| format!("option_key_{i:02}_0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJ"))
        .collect();
    (0..300)
        .map(|i| CatalogObservation {
            provider: "provider_with_a_very_long_name_for_budget_testing_0123456789".into(),
            model_id: format!(
                "claude-opus-9-budget-model-{i:04}-0123456789abcdefghijklmnopqrstuvwxyz"
            ),
            observed_efforts: long_efforts.clone(),
            observed_options: long_options.clone(),
        })
        .collect()
}

fn drift_connector() -> Value {
    json!({
        "id":"drift", "providerId":"generic_webhook", "kind":"notification_sink",
        "builtin":false, "label":"Drift", "enabled":true, "requireHumanApproval":false,
        "redactPayloads":true, "credentialEnv":"HOOK_TOKEN", "target":"ops",
        "endpointUrl":"http://127.0.0.1:18903/drift"
    })
}

#[test]
fn failed_events_only_put_blocks_get_until_recovery() {
    use crate::web_host_routes::connectors_routes::save_with_events_using;
    use std::sync::mpsc::{RecvTimeoutError, channel};

    let dir = temp_root("catalog_get_race");
    let now = fixed_now();
    let mut body = json!({"connectors":[drift_connector()]});
    let events = json!(["gate.failed"]);
    body["connectors"][0]["events"] = events.clone();
    save_with_events_using(&dir, &body, now.timestamp_millis(), |path, base| {
        std::fs::write(path, base.to_string())
    })
    .unwrap();
    body["connectors"][0]["events"] = json!(["model_catalog_drift"]);
    let (started, ready) = channel();
    let (send, received) = channel();
    let choices = ModularChoicesStore::new(&dir);
    std::thread::scope(|scope| {
        let result = save_with_events_using(&dir, &body, now.timestamp_millis(), |_, _| {
            scope.spawn(move || {
                let token = BearerToken::new(TOKEN).unwrap();
                let snap = Snapshot {
                    status: &json!({"snapshot_at":"2026-12-21T10:00:00Z"}),
                    providers: &json!({}),
                };
                let raw = format!(
                    "GET /v1/connectors HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
                );
                started.send(()).unwrap();
                let response = route_with_modular_choices(
                    raw.as_bytes(), &snap, Some(&choices), Some(&token), now,
                );
                send.send(response).unwrap();
            });
            ready.recv().unwrap();
            assert!(matches!(
                received.recv_timeout(std::time::Duration::from_millis(75)),
                Err(RecvTimeoutError::Timeout)
            ));
            Err(std::io::Error::other("base save failed"))
        });
        assert_eq!(result.unwrap_err().status, 503);
    });
    let response = received.recv().unwrap();
    assert_eq!(response.status, 200);
    let doc: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(doc["connectors"][0]["events"], events);
}

#[test]
fn failed_events_only_put_blocks_observation_until_recovery() {
    use crate::web_host_routes::connectors_routes::save_with_events_using;
    let dir = temp_root("catalog_put_race");
    let now = fixed_now();
    let mut body = json!({"connectors":[drift_connector()]});
    std::fs::write(dir.join("connectors.json"), body.to_string()).unwrap();
    body["connectors"][0]["events"] = json!(["model_catalog_drift"]);
    let transport = RecordingTransport::new();
    let observer = ModelDriftStore::new(&dir).with_webhook_transport(transport.clone());
    let reader = ModelDriftStore::new(&dir);
    let (started, ready) = std::sync::mpsc::channel();
    let mut worker = None;
    let result = save_with_events_using(&dir, &body, now.timestamp_millis(), |_, _| {
        assert!(reader.load_catalog_drift().unwrap().connector_events.contains_key("drift"));
        worker = Some(std::thread::spawn(move || {
            started.send(()).unwrap();
            observer.observe_catalog_models(&[unknown_model(999)], now, None).unwrap()
        }));
        ready.recv().unwrap();
        let wait = std::time::Duration::from_millis(50);
        let lock = dir.join("catalog_drift_state.json.lock");
        assert!(fw_core::storage::lock_sidecar(&lock, wait, wait).is_err());
        Err(std::io::Error::other("base save failed"))
    });
    assert_eq!(result.unwrap_err().status, 503);
    assert_eq!(worker.unwrap().join().unwrap().len(), 1);
    assert_eq!(transport.calls(), 0);
    assert!(reader.load_catalog_drift().unwrap().connector_events.is_empty());
}

#[test]
fn failed_connector_save_restores_evicted_history_exactly() {
    use crate::web_host_routes::connectors_routes::save_with_events_using;
    use fw_core::catalog_drift_state::MAX_CATALOG_DRIFT_OVERFLOW_IDS;
    use std::fmt::Write;
    let dir = temp_root("catalog_put_eviction");
    let store = ModelDriftStore::new(&dir);
    let now = fixed_now();
    let mut file = store.load_catalog_drift().unwrap();
    let mut overflow = String::new();
    for id in 0..MAX_CATALOG_DRIFT_OVERFLOW_IDS {
        write!(overflow, "{id:016x}").unwrap();
    }
    file.catalog_drift_seen_overflow = Some(overflow);
    store.save_catalog_unlocked(&mut file, now.timestamp_millis()).unwrap();
    store.observe_catalog_models(&large_catalog_batch(), now, None).unwrap();
    let before = std::fs::read(store.catalog_path()).unwrap();
    let original = store.load_catalog_drift().unwrap();
    let events: Vec<_> = (0..32).map(|i| format!("catalog.updated.custom.event.{i}")).collect();
    let connectors: Vec<_> = (0..32).map(|i| {
        let mut item = drift_connector();
        item["id"] = json!(format!("sink-{i}"));
        item["events"] = json!(events);
        item
    }).collect();
    let body = json!({"connectors":connectors});
    let mut attempted = false;
    let result = save_with_events_using(&dir, &body, now.timestamp_millis(), |_, _| {
        let staged = store.load_catalog_drift().unwrap();
        assert_eq!(staged.connector_events.len(), 32);
        assert_ne!(staged.catalog_drift_seen_overflow, original.catalog_drift_seen_overflow);
        attempted = true;
        Err(std::io::Error::other("base save failed"))
    });
    assert_eq!(result.unwrap_err().status, 503);
    assert!(attempted);
    assert_eq!(std::fs::read(store.catalog_path()).unwrap(), before);
}

#[test]
fn restore_absent_catalog_rejects_redirected_state_dir() {
    let dir = temp_root("catalog_restore_redirect");
    let outside = dir.join("outside");
    std::fs::create_dir(&outside).unwrap();
    let link = crate::storage::tests::RedirectGuard::new(dir.join("state"), &outside);
    let path = outside.join("catalog_drift_state.json");
    std::fs::write(&path, b"keep").unwrap();
    let store = ModelDriftStore::new(&link.0);
    assert!(store.restore_catalog_bytes_unlocked(None).is_err());
    assert_eq!(std::fs::read(path).unwrap(), b"keep");
}

#[test]
fn drift_store_enforces_max_drift_file_bytes_on_write_and_read() {
    let dir = temp_root("catalog_drift_max_bytes");
    let store = ModelDriftStore::new(&dir);
    let now = fixed_now();

    let batch = large_catalog_batch();
    let recorded = store.observe_catalog_models(&batch, now, None).unwrap();
    assert_eq!(recorded.len(), 300);
    let on_disk_len = std::fs::metadata(store.catalog_path()).unwrap().len() as usize;
    assert!(
        on_disk_len <= MAX_DRIFT_FILE_BYTES,
        "persisted catalog drift file ({on_disk_len} bytes) must stay <= MAX_DRIFT_FILE_BYTES"
    );
    assert!(store.load_catalog_drift().is_ok());

    // Replaying the same batch remains deduplicated via seen_ids / overflow ring.
    let replay = store
        .observe_catalog_models(&batch, now + Duration::seconds(30), None)
        .unwrap();
    assert!(replay.is_empty());

    // A hand-crafted file exceeding MAX_DRIFT_FILE_BYTES on disk fails closed on read.
    let mut oversized = std::fs::read(store.catalog_path()).unwrap();
    let last = oversized.pop().unwrap();
    oversized.resize(MAX_DRIFT_FILE_BYTES, b' ');
    oversized.push(last);
    assert_eq!(oversized.len(), MAX_DRIFT_FILE_BYTES + 1);
    std::fs::write(store.catalog_path(), &oversized).unwrap();
    assert_eq!(store.load_catalog_drift(), Err(DriftError::StoreUnavailable));
}

#[test]
fn bulk_ack_scopes_by_ids_or_watermark_and_rejects_conflicting_selectors() {
    let dir = temp_root("catalog_drift_bulk_ack_scope");
    let store = ModelDriftStore::new(&dir);
    let t1 = fixed_now();
    let t2 = t1 + Duration::seconds(60);

    let first = store
        .observe_catalog_models(&[unknown_model(1), unknown_model(2)], t1, None)
        .unwrap();
    let second = store
        .observe_catalog_models(&[unknown_model(3)], t2, None)
        .unwrap();
    assert_eq!(first.len(), 2);
    assert_eq!(second.len(), 1);

    // Conflicting and invalid selector combinations fail closed with InvalidInput.
    for bad in [
        CatalogDriftAckRequest {
            all: true,
            id: Some(first[0].id.clone()),
            ..CatalogDriftAckRequest::default()
        },
        CatalogDriftAckRequest {
            all: true,
            ids: Some(vec![first[0].id.clone()]),
            ..CatalogDriftAckRequest::default()
        },
        CatalogDriftAckRequest {
            id: Some(first[0].id.clone()),
            option_signature: Some(first[0].option_signature.clone()),
            ..CatalogDriftAckRequest::default()
        },
        CatalogDriftAckRequest {
            ids: Some(Vec::new()),
            ..CatalogDriftAckRequest::default()
        },
        CatalogDriftAckRequest {
            ids: Some(vec!["not-valid".into()]),
            ..CatalogDriftAckRequest::default()
        },
        CatalogDriftAckRequest {
            id: Some(first[0].id.clone()),
            max_detected_at_ms: Some(t1.timestamp_millis()),
            ..CatalogDriftAckRequest::default()
        },
    ] {
        assert!(
            matches!(
                store.acknowledge_catalog_drift(&bad, t2),
                Err(DriftError::InvalidInput(_))
            ),
            "expected InvalidInput for {bad:?}"
        );
    }

    // Explicit `ids` bulk ack acknowledges ONLY the listed ID and leaves newer alerts untouched.
    let res_ids = store
        .acknowledge_catalog_drift(
            &CatalogDriftAckRequest {
                ids: Some(vec![first[0].id.clone()]),
                actor: Some("operator".into()),
                ..CatalogDriftAckRequest::default()
            },
            t2,
        )
        .unwrap();
    assert_eq!(res_ids.acknowledged_count, 1);
    assert_eq!(res_ids.unacknowledged_count, 2);

    // Watermarked `all: true` with `max_detected_at_ms: t1` acknowledges remaining t1 entry
    // without touching the newly-arrived t2 entry.
    let res_watermark = store
        .acknowledge_catalog_drift(
            &CatalogDriftAckRequest {
                all: true,
                max_detected_at_ms: Some(t1.timestamp_millis()),
                actor: Some("operator".into()),
                ..CatalogDriftAckRequest::default()
            },
            t2 + Duration::seconds(5),
        )
        .unwrap();
    assert_eq!(res_watermark.acknowledged_count, 1);
    assert_eq!(res_watermark.unacknowledged_count, 1);

    let remaining = store.unacknowledged_catalog_drift().unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, second[0].id);
}
