#[test]
fn webhook_and_connector_hooks_deliver_and_fail_safe() {
    let dir = temp_root("catalog_drift_webhook");
    let ok_transport = MockWebhookTransport::new(false);
    let store = ModelDriftStore::new(&dir).with_signed_test_transport(ok_transport.clone());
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
        assert_eq!(req.headers.len(), 3);
        assert_eq!(req.headers[2].0, "webhook-signature");
        assert!(req.headers[2].1.starts_with("v1,"));
        assert!(!format!("{req:?}").contains(&req.headers[2].1));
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

    // A missing signing key must not fall back to unsigned delivery.
    let unsigned_dir = temp_root("catalog_drift_no_key");
    let mut unsigned = ModelDriftStore::new(&unsigned_dir).with_webhook_transport(ok_transport.clone());
    unsigned.webhook_key = || None;
    unsigned
        .patch_config(
            &DriftConfigPatch {
                catalog_drift_webhook_url: Some("http://127.0.0.1:18777/hook".into()),
                ..DriftConfigPatch::default()
            },
            now.timestamp_millis(),
        )
        .unwrap();
    assert_eq!(unsigned.observe_catalog_models(&obs, now, None).unwrap().len(), 1);
    assert_eq!(ok_transport.calls(), 2);

    // Verify failing transport + panicking hook never break discovery or persistence.
    let failing_dir = temp_root("catalog_drift_failsafe");
    let failing_transport = MockWebhookTransport::new(true);
    let panicking_hook = RecordingHook::new(true);
    let failing_store = ModelDriftStore::new(&failing_dir)
        .with_catalog_hook(panicking_hook.clone())
        .with_signed_test_transport(failing_transport.clone());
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
