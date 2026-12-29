//! Unit and HTTP integration tests for automated new-model / catalog-drift detection.

use super::{
    CatalogDriftAckRequest, CatalogDriftEntry, CatalogDriftHook, CatalogDriftKind,
    CatalogObservation, ModelDriftStore,
    config::DriftConfigPatch,
};
use crate::{
    http::{BearerToken, Snapshot, route_with_provider_eval},
    model_catalog_routes::{ModelCatalogProbe, ProviderDiscovery, discover_with_drift},
    provider_eval::ProviderEvalStore,
    provider_ingest::{
        CustomProviderKind, CustomProviderStore, EnvSecretLookup, IngestTransportError,
        ProviderIngestRequest, ProviderIngestTransport, SampleModelsSpec, TransportRequest,
        TransportResponse, UpsertCustomProviderRequest, ingest_provider_models,
    },
    sse::{EventBus, LiveEvent, RecvOutcome},
    storage::tests::temp_root,
};
use chrono::{DateTime, TimeZone, Utc};
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

fn fixed_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 21, 10, 0, 0).unwrap()
}

struct RecordingHook {
    entries: Mutex<Vec<CatalogDriftEntry>>,
    should_panic: bool,
}

impl RecordingHook {
    fn new(should_panic: bool) -> Arc<Self> {
        Arc::new(Self {
            entries: Mutex::new(Vec::new()),
            should_panic,
        })
    }

    fn entries(&self) -> Vec<CatalogDriftEntry> {
        self.entries.lock().unwrap().clone()
    }
}

impl CatalogDriftHook for RecordingHook {
    fn notify(&self, entry: &CatalogDriftEntry) {
        self.entries.lock().unwrap().push(entry.clone());
        if self.should_panic {
            panic!("simulated catalog drift hook panic");
        }
    }
}

struct MockWebhookTransport {
    requests: Mutex<Vec<TransportRequest>>,
    fail: bool,
    calls: AtomicUsize,
}

impl MockWebhookTransport {
    fn new(fail: bool) -> Arc<Self> {
        Arc::new(Self {
            requests: Mutex::new(Vec::new()),
            fail,
            calls: AtomicUsize::new(0),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn requests(&self) -> Vec<TransportRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl ProviderIngestTransport for MockWebhookTransport {
    fn execute(
        &self,
        request: &TransportRequest,
    ) -> Result<TransportResponse, IngestTransportError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.requests.lock().unwrap().push(request.clone());
        if self.fail {
            return Err(IngestTransportError::Io("connection refused".into()));
        }
        Ok(TransportResponse {
            status: 200,
            body: b"{\"ok\":true}".to_vec(),
            ttft_ms: 1.0,
            total_ms: 2.0,
        })
    }
}

#[test]
fn t3_catalog_recognizes_current_models_and_flags_option_case_changes() {
    let claude = CatalogObservation {
        provider: "claudeAgent".into(),
        model_id: "claude-opus-5-6".into(),
        observed_efforts: ["low", "medium", "high", "xhigh", "max", "ultrathink"]
            .map(String::from)
            .into(),
        observed_options: ["effort", "ultracode", "fastMode", "contextWindow"]
            .map(String::from)
            .into(),
    };
    let mut codex = CatalogObservation {
        provider: "codex".into(),
        model_id: "gpt-6.3-astra".into(),
        observed_efforts: [
            "low",
            "medium",
            "high",
            "xhigh",
            "max",
            "ultra",
            "persistent",
        ]
        .map(String::from)
        .into(),
        observed_options: ["reasoningEffort", "serviceTier", "cyberAccessProgram"]
            .map(String::from)
            .into(),
    };
    let dir = temp_root("t3_catalog_baseline");
    let store = ModelDriftStore::new(&dir);
    let now = fixed_now();
    let sonnet = CatalogObservation {
        model_id: "claude-sonnet-5-6".into(),
        ..claude.clone()
    };
    assert!(
        store
            .observe_catalog_models(&[claude, sonnet, codex.clone()], now, None)
            .unwrap()
            .is_empty()
    );
    codex.observed_options[0] = "reasoningeffort".into();
    codex.observed_efforts.clear();
    let alerts = store.observe_catalog_models(&[codex], now, None).unwrap();
    assert_eq!(alerts.len(), 1);
    assert_eq!(alerts[0].kind, CatalogDriftKind::SchemaChanged);
    assert_eq!(alerts[0].new_options, ["reasoningeffort"]);
    let ack = CatalogDriftAckRequest {
        provider: Some("codex".into()),
        model_id: Some(" gpt-6.3-astra ".into()),
        ..Default::default()
    };
    assert_eq!(
        store
            .acknowledge_catalog_drift(&ack, now)
            .unwrap()
            .acknowledged_count,
        1
    );
}

#[test]
fn detects_new_model_and_schema_drift_once_per_signature_and_emits_sse() {
    let dir = temp_root("catalog_drift_dedup");
    let hook = RecordingHook::new(false);
    let store = ModelDriftStore::new(&dir).with_catalog_hook(hook.clone());
    let bus = EventBus::new();
    let mut sub = bus.subscribe(None).unwrap();
    let now = fixed_now();

    let observations = vec![
        // Known static model matching baseline -> must NOT trigger drift.
        CatalogObservation {
            provider: "claudeAgent".into(),
            model_id: "claude-opus-5-5".into(),
            observed_efforts: vec![
                "low".into(),
                "medium".into(),
                "high".into(),
                "xhigh".into(),
                "max".into(),
                "ultrathink".into(),
            ],
            observed_options: vec!["effort".into()],
        },
        // Brand-new model with novel effort and option -> NewModel drift.
        CatalogObservation {
            provider: "claudeAgent".into(),
            model_id: "claude-opus-future".into(),
            observed_efforts: vec![
                "low".into(),
                "high".into(),
                "ultrathink".into(),
                "ultracode".into(),
            ],
            observed_options: vec!["effort".into(), "service_tier".into()],
        },
        // Known static model gaining a new effort & option -> SchemaChanged drift.
        CatalogObservation {
            provider: "codex".into(),
            model_id: "gpt-6.3-astra".into(),
            observed_efforts: vec!["high".into(), "ultra".into(), "ultracode".into()],
            observed_options: vec!["reasoningEffort".into(), "speed_tier".into()],
        },
    ];

    let first = store
        .observe_catalog_models(&observations, now, Some(&bus))
        .unwrap();
    assert_eq!(first.len(), 2);

    let new_model = first
        .iter()
        .find(|e| e.model_id == "claude-opus-future")
        .unwrap();
    assert_eq!(new_model.kind, CatalogDriftKind::NewModel);
    assert_eq!(new_model.missing_efforts, vec!["ultracode"]);
    assert_eq!(new_model.new_options, vec!["service_tier"]);
    assert!(!new_model.acknowledged);

    let schema_changed = first
        .iter()
        .find(|e| e.model_id == "gpt-6.3-astra")
        .unwrap();
    assert_eq!(schema_changed.kind, CatalogDriftKind::SchemaChanged);
    assert_eq!(schema_changed.missing_efforts, vec!["ultracode"]);
    assert_eq!(schema_changed.new_options, vec!["speed_tier"]);

    // Verify SSE events were emitted once for each novel drift.
    let mut sse_events = Vec::new();
    while let Some(RecvOutcome::Event(ev)) = sub.try_recv() {
        sse_events.push(ev.event);
    }
    assert_eq!(sse_events.len(), 2);
    assert!(matches!(
        &sse_events[0],
        LiveEvent::ModelCatalogDrift {
            provider,
            model_id,
            kind,
            missing_efforts,
            new_options,
            ..
        } if provider == "claudeAgent"
            && model_id == "claude-opus-future"
            && kind == "new_model"
            && missing_efforts == &["ultracode"]
            && new_options == &["service_tier"]
    ));
    assert_eq!(hook.entries().len(), 2);

    // Polling again with the exact same signature must NOT spam SSE, hooks, or duplicate rows.
    let second = store
        .observe_catalog_models(&observations, now + chrono::Duration::seconds(30), Some(&bus))
        .unwrap();
    assert!(second.is_empty());
    assert!(sub.try_recv().is_none());
    assert_eq!(hook.entries().len(), 2);
    assert_eq!(store.unacknowledged_catalog_drift().unwrap().len(), 2);

    // Changing option schema for the same model produces a new signature and fires once.
    let updated_obs = vec![CatalogObservation {
        provider: "claudeAgent".into(),
        model_id: "claude-opus-future".into(),
        observed_efforts: vec![
            "low".into(),
            "high".into(),
            "ultrathink".into(),
            "ultracode".into(),
            "hyperthink".into(),
        ],
        observed_options: vec!["effort".into(), "service_tier".into()],
    }];
    let third = store
        .observe_catalog_models(&updated_obs, now + chrono::Duration::seconds(60), Some(&bus))
        .unwrap();
    assert_eq!(third.len(), 1);
    assert_eq!(third[0].missing_efforts, vec!["hyperthink", "ultracode"]);
    assert_ne!(third[0].option_signature, new_model.option_signature);
    assert_eq!(hook.entries().len(), 3);
    assert!(matches!(sub.try_recv(), Some(RecvOutcome::Event(_))));
}

#[test]
fn webhook_and_connector_hooks_deliver_and_fail_safe() {
    let dir = temp_root("catalog_drift_webhook");
    let ok_transport = MockWebhookTransport::new(false);
    let store = ModelDriftStore::new(&dir).with_webhook_transport(ok_transport.clone());
    let now = fixed_now();

    // Configure loopback webhook URL on DriftConfig.
    store
        .patch_config(
            &DriftConfigPatch {
                catalog_drift_webhook_url: Some("http://127.0.0.1:18777/hook".into()),
                ..DriftConfigPatch::default()
            },
            now.timestamp_millis(),
        )
        .unwrap();

    // Also write strictly 11-field base connectors.json exercising fail-closed
    // redaction, event allowlist (persisted in catalog_drift_state.json),
    // approval gating, and HTTPS rejection alongside valid auto-approved sinks.
    let connectors_doc = json!({
        "connectors": [
            {
                "id": "auto-hook",
                "providerId": "generic_webhook",
                "kind": "notification_sink",
                "label": "Auto Hook",
                "builtin": false,
                "enabled": true,
                "requireHumanApproval": false,
                "redactPayloads": true,
                "credentialEnv": "HOOK_TOKEN",
                "target": "ops",
                "endpointUrl": "http://127.0.0.1:18778/notify"
            },
            {
                "id": "allowlisted-hook",
                "providerId": "generic_webhook",
                "kind": "notification_sink",
                "label": "Allowlisted Hook",
                "builtin": false,
                "enabled": true,
                "requireHumanApproval": false,
                "redactPayloads": true,
                "credentialEnv": "HOOK_TOKEN",
                "target": "ops",
                "endpointUrl": "http://127.0.0.1:18781/events"
            },
            {
                "id": "wrong-event-hook",
                "providerId": "generic_webhook",
                "kind": "notification_sink",
                "label": "Wrong Event Hook",
                "builtin": false,
                "enabled": true,
                "requireHumanApproval": false,
                "redactPayloads": true,
                "credentialEnv": "HOOK_TOKEN",
                "target": "ops",
                "endpointUrl": "http://127.0.0.1:18782/other"
            },
            {
                "id": "missing-redact-hook",
                "providerId": "generic_webhook",
                "kind": "notification_sink",
                "label": "Missing Redact Hook",
                "builtin": false,
                "enabled": true,
                "requireHumanApproval": false,
                "credentialEnv": "HOOK_TOKEN",
                "target": "ops",
                "endpointUrl": "http://127.0.0.1:18783/unredacted"
            },
            {
                "id": "https-hook",
                "providerId": "generic_webhook",
                "kind": "notification_sink",
                "label": "HTTPS Hook",
                "builtin": false,
                "enabled": true,
                "requireHumanApproval": false,
                "redactPayloads": true,
                "credentialEnv": "HOOK_TOKEN",
                "target": "ops",
                "endpointUrl": "https://example.com/notify"
            },
            {
                "id": "gated-hook",
                "providerId": "generic_webhook",
                "kind": "notification_sink",
                "label": "Gated Hook",
                "builtin": false,
                "enabled": true,
                "requireHumanApproval": true,
                "redactPayloads": true,
                "credentialEnv": "HOOK_TOKEN",
                "target": "ops",
                "endpointUrl": "http://127.0.0.1:18779/gated"
            }
        ]
    });
    std::fs::write(
        dir.join("connectors.json"),
        serde_json::to_vec(&connectors_doc).unwrap(),
    )
    .unwrap();
    let opt_in = |id: &str, events: Vec<&str>| {
        let item = connectors_doc["connectors"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == id)
            .unwrap();
        fw_core::catalog_drift_state::ConnectorEventOptIn {
            config_fingerprint: fw_core::catalog_drift_state::connector_config_fingerprint(item)
                .unwrap_or_else(|| "0".repeat(64)),
            events: events.into_iter().map(str::to_owned).collect(),
        }
    };
    store
        .set_connector_events(
            std::collections::BTreeMap::from([
                ("allowlisted-hook".to_owned(), opt_in("allowlisted-hook", vec!["model_catalog_drift"])),
                ("wrong-event-hook".to_owned(), opt_in("wrong-event-hook", vec!["gate.failed"])),
                ("missing-redact-hook".to_owned(), opt_in("missing-redact-hook", vec!["model_catalog_drift"])),
                ("https-hook".to_owned(), opt_in("https-hook", vec!["model_catalog_drift"])),
                ("gated-hook".to_owned(), opt_in("gated-hook", vec!["model_catalog_drift"])),
            ]),
            now.timestamp_millis(),
        )
        .unwrap();

    let obs = vec![CatalogObservation {
        provider: "claudeAgent".into(),
        model_id: "claude-opus-5-6".into(),
        observed_efforts: vec!["high".into(), "ultracode".into()],
        observed_options: vec!["effort".into()],
    }];
    let recorded = store.observe_catalog_models(&obs, now, None).unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(ok_transport.calls(), 2);
    let reqs = ok_transport.requests();
    let urls: Vec<String> = reqs.iter().map(|r| r.url.clone()).collect();
    assert!(urls.contains(&"http://127.0.0.1:18777/hook".to_owned()));
    assert!(urls.contains(&"http://127.0.0.1:18781/events".to_owned()));
    assert!(!urls.iter().any(|u| u.contains("18778") || u.contains("18779") || u.contains("18782") || u.contains("18783") || u.contains("example.com")));
    for req in &reqs {
        // LoopbackIngestTransport injects Content-Type itself; never duplicate it.
        assert!(
            req.headers
                .iter()
                .all(|(k, _)| !k.eq_ignore_ascii_case("content-type"))
        );
        let body: Value = serde_json::from_slice(&req.body).unwrap();
        assert_eq!(body["event"], "model_catalog_drift");
        assert!(body["connector_id"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(body["title"].as_str().is_some_and(|s| s.contains("claude-opus-5-6")));
        assert!(body["body"].as_str().is_some_and(|s| s.contains("ultracode")));
    }

    // Verify failing transport + panicking hook never break discovery or persistence.
    let failing_dir = temp_root("catalog_drift_failsafe");
    let failing_transport = MockWebhookTransport::new(true);
    let panicking_hook = RecordingHook::new(true);
    let failing_store = ModelDriftStore::new(&failing_dir)
        .with_catalog_hook(panicking_hook.clone())
        .with_webhook_transport(failing_transport.clone());
    failing_store
        .patch_config(
            &DriftConfigPatch {
                catalog_drift_webhook_url: Some("http://127.0.0.1:18780/dead".into()),
                ..DriftConfigPatch::default()
            },
            now.timestamp_millis(),
        )
        .unwrap();
    let recorded = failing_store
        .observe_catalog_models(&obs, now, None)
        .unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(panicking_hook.entries().len(), 1);
    assert_eq!(failing_transport.calls(), 1);
    assert_eq!(failing_store.unacknowledged_catalog_drift().unwrap().len(), 1);
}

#[test]
fn http_catalog_drift_read_and_ack_routes_enforce_auth_and_validation() {
    let dir = temp_root("catalog_drift_http_routes");
    let eval_store = ProviderEvalStore::new(&dir);
    let token = BearerToken::new(TOKEN).unwrap();
    let status = json!({"snapshot_at": "2026-12-21T10:00:00Z"});
    let providers = json!({});
    let snap = Snapshot {
        status: &status,
        providers: &providers,
    };
    let now = fixed_now();

    let send = |method: &str, path: &str, body: Option<&str>, auth: bool| {
        let mut raw = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n");
        if auth {
            raw.push_str(&format!("Authorization: Bearer {TOKEN}\r\n"));
        }
        if let Some(b) = body {
            raw.push_str(&format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n",
                b.len()
            ));
        }
        raw.push_str("\r\n");
        if let Some(b) = body {
            raw.push_str(b);
        }
        route_with_provider_eval(
            raw.as_bytes(),
            &snap,
            Some(&eval_store),
            Some(&token),
            now,
        )
    };

    // Unauthenticated requests are rejected.
    assert_eq!(send("GET", "/v1/models/drift/catalog", None, false).status, 401);
    assert_eq!(
        send("POST", "/v1/models/drift/catalog/ack", Some(r#"{"all":true}"#), false).status,
        401
    );

    // Wrong methods return 405.
    assert_eq!(send("POST", "/v1/models/drift/catalog", Some("{}"), true).status, 405);
    assert_eq!(send("GET", "/v1/models/drift/catalog/ack", None, true).status, 405);

    // Seed two catalog drift detections directly via the canonical drift store.
    let recorded = eval_store
        .drift()
        .observe_catalog_models(
            &[
                CatalogObservation {
                    provider: "claudeAgent".into(),
                    model_id: "claude-opus-5-6".into(),
                    observed_efforts: vec!["high".into(), "ultracode".into()],
                    observed_options: vec!["effort".into()],
                },
                CatalogObservation {
                    provider: "codex".into(),
                    model_id: "gpt-6.4-nova".into(),
                    observed_efforts: vec!["high".into(), "ultra".into()],
                    observed_options: vec!["reasoningEffort".into()],
                },
            ],
            now,
            None,
        )
        .unwrap();
    assert_eq!(recorded.len(), 2);

    // Both /v1/models/drift and /v1/models/drift/catalog expose unacknowledged entries.
    let main_resp = send("GET", "/v1/models/drift", None, true);
    assert_eq!(main_resp.status, 200);
    let main_json: Value = serde_json::from_slice(&main_resp.body).unwrap();
    assert_eq!(main_json["unacknowledged_catalog_drift_count"], 2);
    assert_eq!(
        main_json["unacknowledged_catalog_drift"].as_array().unwrap().len(),
        2
    );

    let cat_resp = send("GET", "/v1/models/drift/catalog", None, true);
    assert_eq!(cat_resp.status, 200);
    let cat_json: Value = serde_json::from_slice(&cat_resp.body).unwrap();
    assert_eq!(cat_json["total_count"], 2);
    assert_eq!(cat_json["unacknowledged_count"], 2);

    // Invalid ack payloads fail closed with 400.
    for bad_ack in [
        "{}",
        r#"{"provider":"codex"}"#,
        r#"{"id":""}"#,
        r#"{"id":"not-a-drift-id"}"#,
        r#"{"id":"mcd-0123456789ABCDEF"}"#,
        r#"{"provider":"codex","model_id":"gpt-6.4-nova","option_signature":"short"}"#,
        r#"{"provider":"codex","model_id":"gpt-6.4-nova","option_signature":"0123456789ABCDEF"}"#,
    ] {
        assert_eq!(
            send("POST", "/v1/models/drift/catalog/ack", Some(bad_ack), true).status,
            400,
            "{bad_ack}"
        );
    }

    // Acknowledge one entry by ID.
    let first_id = &recorded[0].id;
    let ack_one = send(
        "POST",
        "/v1/models/drift/catalog/ack",
        Some(&format!(r#"{{"id":"{first_id}","actor":"orchestrator"}}"#)),
        true,
    );
    assert_eq!(ack_one.status, 200);
    let ack_one_json: Value = serde_json::from_slice(&ack_one.body).unwrap();
    assert_eq!(ack_one_json["acknowledged_count"], 1);
    assert_eq!(ack_one_json["unacknowledged_count"], 1);

    // Acknowledge remaining by all: true.
    let ack_all = send(
        "POST",
        "/v1/models/drift/catalog/ack",
        Some(r#"{"all":true}"#),
        true,
    );
    assert_eq!(ack_all.status, 200);
    let ack_all_json: Value = serde_json::from_slice(&ack_all.body).unwrap();
    assert_eq!(ack_all_json["acknowledged_count"], 1);
    assert_eq!(ack_all_json["unacknowledged_count"], 0);

    // Re-checking /v1/models/drift/catalog shows 0 unacknowledged and 2 total retained.
    let after: Value =
        serde_json::from_slice(&send("GET", "/v1/models/drift/catalog", None, true).body).unwrap();
    assert_eq!(after["total_count"], 2);
    assert_eq!(after["unacknowledged_count"], 0);

    // Invalid webhook URLs in PATCH /v1/models/drift/config fail closed with 400
    // (including URLs that outbound connector validation would drop).
    for bad_url in [
        r#"{"catalog_drift_webhook_url":"http://example.com/hook"}"#,
        r#"{"catalog_drift_webhook_url":"http://127.0.0.1:18777/hook?token=abc"}"#,
        r#"{"catalog_drift_webhook_url":"http://127.0.0.1:0/hook"}"#,
    ] {
        assert_eq!(
            send("PATCH", "/v1/models/drift/config", Some(bad_url), true).status,
            400,
            "{bad_url}"
        );
    }
    let _ = CatalogDriftAckRequest::default();
}

#[test]
fn discovery_and_provider_ingest_trigger_catalog_drift_hook_end_to_end() {
    struct NewModelProbe;
    impl ModelCatalogProbe for NewModelProbe {
        fn providers(&self) -> Vec<String> {
            vec!["claudeAgent".into()]
        }
        fn discover(&self, provider: &str, _refresh: bool) -> Option<ProviderDiscovery> {
            if provider != "claudeAgent" {
                return None;
            }
            Some(ProviderDiscovery {
                models: vec![crate::model_catalog_routes::DiscoveredModel {
                    sundowned: false,
                    superseded_by: None,
                    id: "claude-opus-5-6".into(),
                    label: "Claude Opus 5.6".into(),
                    supported_effort_levels: vec![
                        "low".into(),
                        "medium".into(),
                        "high".into(),
                        "ultrathink".into(),
                        "ultracode".into(),
                    ],
                    tier: Some("flagship".into()),
                    capabilities: Default::default(),
                    option_keys: vec!["effort".into(), "ultracode_mode".into()],
                    raw_observed_efforts: None,
                }],
                fetched_at: fixed_now(),
                live: true,
            })
        }
    }

    let dir = temp_root("catalog_drift_e2e_discovery");
    let drift = ModelDriftStore::new(&dir);
    let registry = crate::model_registry::ModelRegistry::new(&dir);
    let bus = EventBus::new();
    let mut sub = bus.subscribe(None).unwrap();

    // First catalog poll triggers drift + SSE.
    let resp = discover_with_drift(
        &NewModelProbe,
        false,
        b"",
        Some(&registry),
        Some(&drift),
        Some(&bus),
        fixed_now(),
    );
    assert_eq!(resp.status, 200);
    let unack = drift.unacknowledged_catalog_drift().unwrap();
    assert_eq!(unack.len(), 1);
    assert_eq!(unack[0].model_id, "claude-opus-5-6");
    assert_eq!(unack[0].missing_efforts, vec!["ultracode"]);
    assert_eq!(unack[0].new_options, vec!["ultracode_mode"]);
    assert!(matches!(sub.try_recv(), Some(RecvOutcome::Event(_))));

    // Second catalog poll does not duplicate or re-emit SSE.
    let resp2 = discover_with_drift(
        &NewModelProbe,
        false,
        b"",
        Some(&registry),
        Some(&drift),
        Some(&bus),
        fixed_now() + chrono::Duration::seconds(15),
    );
    assert_eq!(resp2.status, 200);
    assert!(sub.try_recv().is_none());
    assert_eq!(drift.unacknowledged_catalog_drift().unwrap().len(), 1);

    // Custom provider /v1/models ingest also admits novel effort slugs and triggers catalog drift.
    let ingest_dir = temp_root("catalog_drift_e2e_ingest");
    let custom_store = CustomProviderStore::new(&ingest_dir);
    custom_store
        .upsert(
            UpsertCustomProviderRequest {
                id: "anthro-live".into(),
                display_name: "Anthropic Live".into(),
                kind: CustomProviderKind::AnthropicCompatible,
                base_url: "https://api.anthropic.com".into(),
                api_key_env: None,
                default_model: None,
                ingested_models: None,
            },
            fixed_now(),
        )
        .unwrap();

    struct ModelsTransport;
    impl ProviderIngestTransport for ModelsTransport {
        fn execute(
            &self,
            _request: &TransportRequest,
        ) -> Result<TransportResponse, IngestTransportError> {
            Ok(TransportResponse {
                status: 200,
                body: br#"{"data":[{"id":"claude-opus-5-6","effort_levels":["low","high","ultrathink","ultracode"]},{"id":"claude-sonnet-5-6"}]}"#.to_vec(),
                ttft_ms: 5.0,
                total_ms: 10.0,
            })
        }
    }

    let report = ingest_provider_models(
        &custom_store,
        ProviderIngestRequest {
            provider_id: "anthro-live".into(),
            sample_models: Some(SampleModelsSpec::Limit(5)),
            model_ids: None,
            run_speed_probe: false,
        },
        &ModelsTransport,
        &EnvSecretLookup,
        fixed_now(),
    )
    .unwrap();
    assert_eq!(report.ingested_count, 2);
    // Explicit catalog effort slug ("ultracode") admitted safely.
    assert!(
        report.ingested_models[0]
            .effort_levels
            .contains(&"ultracode".to_owned())
    );
    // Known Claude 5.x model without explicit effort_levels inherits family-prefix defaults including ultrathink.
    assert!(
        report.ingested_models[1]
            .effort_levels
            .contains(&"ultrathink".to_owned())
    );

    // Verify canonical drift store in the same state_dir only flagged the novel Opus effort.
    let ingest_drift = ModelDriftStore::new(&ingest_dir)
        .unacknowledged_catalog_drift()
        .unwrap();
    assert_eq!(ingest_drift.len(), 1);
    assert!(ingest_drift.iter().any(|e| {
        e.provider == "anthro-live"
            && e.model_id == "claude-opus-5-6"
            && e.missing_efforts == vec!["ultracode"]
    }));

    // Verify preflighted HTTP dispatch resolves ModelDriftStore via custom_providers without provider_eval.
    let token = BearerToken::new(TOKEN).unwrap();
    let status = json!({"snapshot_at": "2026-12-21T10:00:00Z"});
    let providers = json!({});
    let snap = Snapshot { status: &status, providers: &providers };
    let raw = format!(
        "GET /v1/models/drift/catalog HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
    );
    let resp = crate::http::route_with_custom_providers(
        raw.as_bytes(),
        &snap,
        Some(&custom_store),
        None,
        None,
        Some(&token),
        fixed_now(),
    );
    assert_eq!(resp.status, 200);
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(body["unacknowledged_count"], 1);
}

#[test]
fn webhook_url_validation_blocks_ssrf_https_and_path_secrets() {
    for good in [
        "http://127.0.0.1:18777/hook",
        "http://localhost:8080/notify",
        "http://[::1]:9000/drift",
    ] {
        assert!(super::catalog::validate_webhook_url(good).is_ok(), "{good}");
    }
    for bad in [
        "https://example.com/hook",
        "https://127.0.0.1:8443/hook",
        concat!("http://", "169.254.169.254/latest/meta-data"),
        concat!("http://", "10.0.0.1/hook"),
        "http://0.0.0.0:8080/hook",
        "http://2130706433/hook",
        "http://0x7f000001/hook",
        "http://127.0.0.1:8080/../secret",
        "http://127.0.0.1:8080/%2e%2e/secret",
        "http://127.0.0.1:8080/services/T00/B00/opaque",
        "http://127.0.0.1:8080/webhooks/123",
        "http://127.0.0.1:8080/%77ebhooks/123",
        "http://127.0.0.1:8080/bot12345:opaque/send",
        "http://127.0.0.1:8080/send/0123456789abcdefghij",
        "http://user:pass@127.0.0.1:8080/hook",
        "http://127.0.0.1:8080/hook?foo=bar",
        "http://127.0.0.1:8080/hook#frag",
        "http://127.0.0.1:8080/hook%20space",
        "http://127.0.0.1:0/hook",
    ] {
        assert!(super::catalog::validate_webhook_url(bad).is_err(), "{bad}");
    }
}

#[test]
fn webhook_fanout_caps_targets_per_notification() {
    let dir = temp_root("catalog_drift_webhook_cap");
    let transport = MockWebhookTransport::new(false);
    let store = ModelDriftStore::new(&dir).with_webhook_transport(transport.clone());
    let connectors: Vec<Value> = (0..12)
        .map(|i| {
            json!({
                "id": format!("hook-{i}"),
                "providerId": "generic_webhook",
                "kind": "notification_sink",
                "label": format!("Hook {i}"),
                "builtin": false,
                "enabled": true,
                "requireHumanApproval": false,
                "redactPayloads": true,
                "credentialEnv": "HOOK_TOKEN",
                "target": "ops",
                "endpointUrl": format!("http://127.0.0.1:{}/hook", 18800 + i)
            })
        })
        .collect();
    std::fs::write(
        dir.join("connectors.json"),
        serde_json::to_vec(&json!({"connectors": connectors})).unwrap(),
    )
    .unwrap();
    let events_map: std::collections::BTreeMap<
        String,
        fw_core::catalog_drift_state::ConnectorEventOptIn,
    > = connectors
        .iter()
        .map(|item| {
            let id = item["id"].as_str().unwrap().to_owned();
            let fp = fw_core::catalog_drift_state::connector_config_fingerprint(item).unwrap();
            (
                id,
                fw_core::catalog_drift_state::ConnectorEventOptIn {
                    config_fingerprint: fp,
                    events: vec!["model_catalog_drift".to_owned()],
                },
            )
        })
        .collect();
    store
        .set_connector_events(events_map, fixed_now().timestamp_millis())
        .unwrap();
    let obs = vec![CatalogObservation {
        provider: "claudeAgent".into(),
        model_id: "claude-opus-5-6".into(),
        observed_efforts: vec!["high".into(), "ultracode".into()],
        observed_options: vec!["effort".into()],
    }];
    store.observe_catalog_models(&obs, fixed_now(), None).unwrap();
    assert_eq!(
        transport.calls(),
        super::catalog::MAX_WEBHOOK_TARGETS_PER_NOTIFICATION
    );
}
