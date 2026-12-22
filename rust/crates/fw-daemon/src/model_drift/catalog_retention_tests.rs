//! Regression tests for >256-model catalog drift deduplication/retention
//! (including acknowledgment preservation) and `/v1/connectors` -> webhook opt-in.

use super::{
    CatalogDriftAckRequest, CatalogDriftEntry, CatalogDriftHook, CatalogObservation,
    ModelDriftStore,
    catalog::{MAX_CATALOG_DRIFT_ENTRIES, MAX_CATALOG_DRIFT_SEEN_IDS},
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
fn large_catalog_replay_over_256_models_never_retriggers_and_preserves_acks() {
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

    // Acknowledge the very first (oldest) entries — previously these were
    // preferentially evicted as soon as the 257th model appeared.
    let acked_ids: Vec<String> = first.iter().take(3).map(|e| e.id.clone()).collect();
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

    // Refresh with 260 ordered unknown models (the original 256 + 4 brand-new models).
    let expanded: Vec<CatalogObservation> = (0..(MAX_CATALOG_DRIFT_ENTRIES + 4))
        .map(unknown_model)
        .collect();
    let second = store
        .observe_catalog_models(&expanded, now + Duration::seconds(30), Some(&bus))
        .unwrap();
    assert_eq!(second.len(), 4);
    assert_eq!(hook.len(), MAX_CATALOG_DRIFT_ENTRIES + 4);
    let mut second_sse = 0usize;
    while matches!(sub.try_recv(), Some(RecvOutcome::Event(_))) {
        second_sse += 1;
    }
    assert_eq!(second_sse, 4);

    // Acknowledged entries must NOT have been preferentially evicted.
    let persisted = store.load().unwrap();
    assert_eq!(persisted.catalog_drift.len(), MAX_CATALOG_DRIFT_ENTRIES);
    for id in &acked_ids {
        let retained = persisted
            .catalog_drift
            .iter()
            .find(|e| &e.id == id)
            .expect("acknowledged entry must not be preferentially evicted");
        assert!(retained.acknowledged);
    }

    // Replaying the exact same >256-model ordered catalog multiple times must NOT
    // re-trigger duplicate alerts, SSE events, or hook notifications.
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

    let persisted = store.load().unwrap();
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

    // Adding a genuinely new 4,098th model changes the snapshot digest, detects
    // the new model, and avoids a full 4,098-entry FIFO eviction cascade.
    let mut expanded = observations;
    expanded.push(unknown_model(count));
    let third = store
        .observe_catalog_models(&expanded, now + Duration::seconds(60), Some(&bus))
        .unwrap();
    assert!(
        third.iter().any(|e| e.model_id == format!("claude-opus-6-{count}")),
        "new 4,098th signature must be detected when snapshot changes"
    );
    assert!(
        third.len() <= 2,
        "expanding a 4,097-model catalog by 1 must not cascade-replay all entries (got {})",
        third.len()
    );

    // Replaying the expanded 4,098-model snapshot again emits 0 new alerts.
    let hook_after_expand = hook.len();
    while matches!(sub.try_recv(), Some(RecvOutcome::Event(_))) {}
    let fourth = store
        .observe_catalog_models(&expanded, now + Duration::seconds(90), Some(&bus))
        .unwrap();
    assert!(fourth.is_empty());
    assert!(sub.try_recv().is_none());
    assert_eq!(hook.len(), hook_after_expand);

    // Corrupting a persisted snapshot digest fails closed with StoreUnavailable.
    let state_path = dir.join("model_drift_state.json");
    let mut raw: Value = serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
    raw["catalog_drift_snapshot_digests"] = json!(["not-a-sha256"]);
    std::fs::write(&state_path, serde_json::to_vec(&raw).unwrap()).unwrap();
    assert!(store.load().is_err());
}
