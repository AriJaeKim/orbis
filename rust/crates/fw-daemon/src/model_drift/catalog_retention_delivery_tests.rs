#[test]
fn settings_api_persists_connector_events_and_webhook_delivers_only_to_opted_in() {
    let dir = temp_root("catalog_drift_connectors_api");
    let token = BearerToken::new(TOKEN).unwrap();
    let status = json!({"snapshot_at": "2026-12-21T10:00:00Z"});
    let providers = json!({});
    let snap = Snapshot {
        status: &status.into(),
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
    let store = ModelDriftStore::new(&dir).with_signed_test_transport(transport.clone());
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
