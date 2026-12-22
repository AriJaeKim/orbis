use super::*;

#[test]
fn hintless_rediscovery_preserves_stored_caps_and_carbon_clamps_registry_efforts() {
    struct RediscoveryProbe;
    impl ModelCatalogProbe for RediscoveryProbe {
        fn providers(&self) -> Vec<String> {
            vec!["claudeAgent".into(), "claude".into(), "antigravity".into()]
        }
        fn discover(&self, provider: &str, _refresh: bool) -> Option<ProviderDiscovery> {
            match provider {
                "claudeAgent" => project_t3(
                    provider,
                    &json!({
                        "enabled": true, "installed": true, "status": "ready",
                        "checkedAt": "2026-12-07T10:00:00Z",
                        "models": [
                            { "slug": "claude-sonnet-5-6" },
                            { "slug": "claude-opus-5-6" }
                        ]
                    }),
                ),
                "claude" => project_t3(
                    provider,
                    &json!({
                        "enabled": true, "installed": true, "status": "ready",
                        "checkedAt": "2026-12-07T10:00:00Z",
                        "models": [{ "slug": "claude-opus-5-6" }]
                    }),
                ),
                "antigravity" => project_t3(
                    provider,
                    &json!({
                        "enabled": true, "installed": true, "status": "ready",
                        "checkedAt": "2026-12-07T10:00:00Z",
                        "models": [{
                            "slug": "gemini-4-carbon",
                            "supported_effort_levels": ["xhigh"],
                            "capabilities": {
                                "optionDescriptors": [{
                                    "id": "thought_level",
                                    "options": [{"id": "xhigh"}]
                                }]
                            }
                        }]
                    }),
                ),
                _ => None,
            }
        }
    }

    let root = crate::storage::tests::temp_root("catalog-hintless-rediscovery");
    let registry = crate::model_registry::ModelRegistry::new(root);
    registry
        .ingest_discovered_models(
            "claudeAgent",
            [
                (
                    "claude-sonnet-5-6",
                    crate::model_registry::Capabilities {
                        supports_reasoning_effort: Some(false),
                        ..Default::default()
                    },
                ),
                (
                    "claude-opus-5-6",
                    crate::model_registry::Capabilities {
                        supports_reasoning_effort: Some(true),
                        supported_effort_levels: Some(vec![
                            "low".into(),
                            "medium".into(),
                            "high".into(),
                        ]),
                        ..Default::default()
                    },
                ),
            ],
            Utc::now(),
        )
        .unwrap();

    let resp = discover(&RediscoveryProbe, false, b"", Some(&registry), Utc::now());
    assert_eq!(resp.status, 200);
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    let providers = body["providers"].as_array().unwrap();
    let ca = providers.iter().find(|p| p["provider"] == "claudeAgent").unwrap();
    let ca_models = ca["models"].as_array().unwrap();
    let cat_sonnet = ca_models.iter().find(|m| m["id"] == "claude-sonnet-5-6").unwrap();
    assert_eq!(cat_sonnet["supports_reasoning_effort"], json!(false));
    assert_eq!(cat_sonnet["supported_effort_levels"], json!([]));
    assert!(cat_sonnet.get("option_key").is_none());
    assert!(cat_sonnet.get("ultracode").is_none());

    let cat_opus = ca_models.iter().find(|m| m["id"] == "claude-opus-5-6").unwrap();
    assert_eq!(cat_opus["supported_effort_levels"], json!(["low", "medium", "high"]));
    assert_eq!(cat_opus["default_effort"], "medium");

    let stored = registry.list().unwrap();
    let reg_sonnet = stored
        .iter()
        .find(|m| m.provider_id == "claudeAgent" && m.model_id == "claude-sonnet-5-6")
        .unwrap();
    assert_eq!(reg_sonnet.capabilities.supports_reasoning_effort, Some(false));
    assert_eq!(reg_sonnet.capabilities.supported_effort_levels, None);

    let reg_opus = stored
        .iter()
        .find(|m| m.provider_id == "claudeAgent" && m.model_id == "claude-opus-5-6")
        .unwrap();
    assert_eq!(
        reg_opus.capabilities.supported_effort_levels,
        Some(vec!["low".into(), "medium".into(), "high".into()])
    );

    let reg_fresh_claude = stored
        .iter()
        .find(|m| m.provider_id == "claude" && m.model_id == "claude-opus-5-6")
        .unwrap();
    assert_eq!(reg_fresh_claude.probe_status, crate::model_registry::Status::Pending);
    assert_eq!(
        reg_fresh_claude.capabilities.supported_effort_levels,
        Some(
            fw_core::direct_cli_runner::CLAUDE_56_EFFORTS
                .into_iter()
                .map(str::to_owned)
                .collect()
        )
    );

    let reg_carbon = stored
        .iter()
        .find(|m| m.provider_id == "antigravity" && m.model_id == "gemini-4-carbon")
        .unwrap();
    assert_eq!(
        reg_carbon.capabilities.supported_effort_levels,
        Some(vec!["low".into(), "medium".into(), "high".into()])
    );
}

#[test]
fn hintless_rediscovery_preserves_disabled_reasoning_for_helium_and_carbon() {
    struct GeminiProbe(bool);
    impl ModelCatalogProbe for GeminiProbe {
        fn providers(&self) -> Vec<String> { vec!["antigravity".into()] }
        fn discover(&self, provider: &str, _refresh: bool) -> Option<ProviderDiscovery> {
            if provider != "antigravity" { return None; }
            let models = if self.0 {
                json!([
                    {"slug": "gemini-4-carbon", "capabilities": {
                        "optionDescriptors": [{"id": "thought_level", "options": [{"id": "xhigh"}]}]
                    }},
                    {"slug": "gemini-helium", "capabilities": {
                        "optionDescriptors": [{"id": "thought_level", "options": [{"id": "low"}, {"id": "high"}]}]
                    }}
                ])
            } else {
                json!([{"slug": "gemini-4-carbon"}, {"slug": "gemini-helium"}])
            };
            project_t3(provider, &json!({
                "enabled": true, "installed": true, "status": "ready",
                "checkedAt": "2026-12-07T10:00:00Z", "models": models
            }))
        }
    }

    for pinned in [false, true] {
        let tag = if pinned { "gemini-pinned" } else { "gemini-unpinned" };
        let store = crate::provider_ingest::CustomProviderStore::new(
            crate::storage::tests::temp_root(tag),
        );
        let disabled = crate::model_registry::Capabilities {
            supports_reasoning_effort: Some(false), ..Default::default()
        };
        store.registry.ingest_discovered_models(
            "antigravity",
            [("gemini-4-carbon", disabled.clone()), ("gemini-helium", disabled)],
            Utc::now(),
        ).unwrap();
        if pinned {
            let empty = json!({});
            let snap = Snapshot { status: &empty, providers: &empty };
            let token = BearerToken::new("test-secret-token-0123456789abcdef01").unwrap();
            let body = r#"{"capabilities":{"supports_reasoning_effort":false},"pinned_by_user":true}"#;
            for id in ["gemini-4-carbon", "gemini-helium"] {
                let req = format!(
                    "PUT /v1/models/registry/{id}?provider_id=antigravity HTTP/1.1\r\n\
                     Host: 127.0.0.1\r\nAuthorization: Bearer test-secret-token-0123456789abcdef01\r\n\
                     Content-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                let res = crate::http::route_with_custom_providers(
                    req.as_bytes(), &snap, Some(&store), None, None, Some(&token), Utc::now(),
                );
                assert_eq!(res.status, 200, "{id}");
            }
        }

        let resp = discover(&GeminiProbe(false), false, b"", Some(&store.registry), Utc::now());
        assert_eq!(resp.status, 200);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        let ag_models = body["providers"].as_array().unwrap().iter()
            .find(|p| p["provider"] == "antigravity").unwrap()["models"].as_array().unwrap();
        let stored = store.registry.list().unwrap();
        for (id, label) in [("gemini-4-carbon", "Gemini 4 Carbon"), ("gemini-helium", "Gemini Helium")] {
            let cat = ag_models.iter().find(|m| m["id"] == id).unwrap();
            assert_eq!(cat["label"], label, "pinned={pinned} {id}");
            assert_eq!(cat["supports_reasoning_effort"], json!(false), "pinned={pinned} {id}");
            assert_eq!(cat["supported_effort_levels"], json!([]), "pinned={pinned} {id}");
            assert!(cat.get("default_effort").is_none() && cat.get("option_key").is_none());

            let reg = stored.iter().find(|m| m.provider_id == "antigravity" && m.model_id == id).unwrap();
            assert_eq!(reg.efficiency_profile.pinned_by_user, pinned);
            assert_eq!(reg.capabilities.supports_reasoning_effort, Some(false));
            assert_eq!(reg.capabilities.supported_effort_levels, None);
            let view = reg.view();
            assert!(view.get("default_effort").is_none() && view.get("option_key").is_none());
        }

        // Explicit upstream effort lists stay non-inferred and update unpinned rows only,
        // including in the actual returned GET /v1/models/catalog response body.
        let explicit_resp = discover(&GeminiProbe(true), false, b"", Some(&store.registry), Utc::now());
        assert_eq!(explicit_resp.status, 200);
        let explicit_body: Value = serde_json::from_slice(&explicit_resp.body).unwrap();
        let explicit_models = explicit_body["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["provider"] == "antigravity")
            .unwrap()["models"]
            .as_array()
            .unwrap();
        let after = store.registry.list().unwrap();
        for (id, efforts) in [
            ("gemini-4-carbon", vec!["low".into(), "medium".into(), "high".into()]),
            ("gemini-helium", vec!["low".into(), "medium".into(), "high".into(), "xhigh".into()]),
        ] {
            let cat = explicit_models.iter().find(|m| m["id"] == id).unwrap();
            if pinned {
                assert_eq!(cat["supports_reasoning_effort"], json!(false), "{id}");
                assert_eq!(cat["supported_effort_levels"], json!([]), "{id}");
                assert!(cat.get("default_effort").is_none() && cat.get("option_key").is_none(), "{id}");
            } else {
                assert!(cat.get("supports_reasoning_effort").is_none(), "{id}");
                assert_eq!(cat["supported_effort_levels"], json!(efforts), "{id}");
                assert_eq!(cat["default_effort"], "high", "{id}");
                assert_eq!(cat["option_key"], "thought_level", "{id}");
            }
            let reg = after.iter().find(|m| m.provider_id == "antigravity" && m.model_id == id).unwrap();
            assert_eq!(reg.capabilities.supports_reasoning_effort, Some(!pinned), "{id}");
            assert_eq!(reg.capabilities.supported_effort_levels, (!pinned).then_some(efforts), "{id}");
        }
    }
}

#[test]
fn catalog_response_honors_pinned_and_user_custom_overrides_after_explicit_rediscovery() {
    struct ExplicitProbe;
    impl ModelCatalogProbe for ExplicitProbe {
        fn providers(&self) -> Vec<String> {
            vec!["claudeAgent".into(), "claude".into()]
        }
        fn discover(&self, provider: &str, _refresh: bool) -> Option<ProviderDiscovery> {
            let models = match provider {
                "claudeAgent" => json!([
                    {
                        "slug": "claude-opus-5-6",
                        "capabilities": {
                            "optionDescriptors": [{
                                "id": "effort",
                                "options": [{"id": "low"}, {"id": "medium"}, {"id": "high"}, {"id": "ultrathink"}]
                            }]
                        }
                    },
                    {
                        "slug": "claude-sonnet-5-6",
                        "capabilities": {
                            "optionDescriptors": [{
                                "id": "effort",
                                "options": [{"id": "low"}, {"id": "medium"}, {"id": "high"}]
                            }]
                        }
                    }
                ]),
                "claude" => json!([
                    {
                        "slug": "claude-opus-5-6",
                        "capabilities": { "thinking": false }
                    },
                    {
                        "slug": "claude-sonnet-5-6",
                        "capabilities": {
                            "optionDescriptors": [{
                                "id": "effort",
                                "options": [{"id": "low"}, {"id": "medium"}, {"id": "high"}]
                            }]
                        }
                    }
                ]),
                _ => return None,
            };
            project_t3(
                provider,
                &json!({
                    "enabled": true, "installed": true, "status": "ready",
                    "checkedAt": "2026-12-07T10:00:00Z", "models": models
                }),
            )
        }
    }

    let store = crate::provider_ingest::CustomProviderStore::new(
        crate::storage::tests::temp_root("catalog-locked-overrides"),
    );
    let empty = json!({});
    let snap = Snapshot { status: &empty, providers: &empty };
    let token = BearerToken::new("test-secret-token-0123456789abcdef01").unwrap();
    let call = |method: &str, path: &str, body: &str| {
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\
             Authorization: Bearer test-secret-token-0123456789abcdef01\r\n\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let res = crate::http::route_with_custom_providers(
            req.as_bytes(), &snap, Some(&store), None, None, Some(&token), Utc::now(),
        );
        assert_eq!(res.status, 200, "{method} {path}: {}", String::from_utf8_lossy(&res.body));
    };

    // Auto-ingested claudeAgent models pinned via PUT (narrowed efforts + disabled reasoning).
    store.registry.ingest_discovered_models(
        "claudeAgent",
        [
            ("claude-opus-5-6", crate::model_registry::Capabilities::default()),
            ("claude-sonnet-5-6", crate::model_registry::Capabilities::default()),
        ],
        Utc::now(),
    ).unwrap();
    call(
        "PUT",
        "/v1/models/registry/claude-opus-5-6?provider_id=claudeAgent",
        r#"{"capabilities":{"supports_reasoning_effort":true,"supported_effort_levels":["low","high"]},"pinned_by_user":true}"#,
    );
    call(
        "PUT",
        "/v1/models/registry/claude-sonnet-5-6?provider_id=claudeAgent",
        r#"{"capabilities":{"supports_reasoning_effort":false},"pinned_by_user":true}"#,
    );

    // User-custom claude models (one re-enabling efforts over upstream thinking:false, one disabling over optionDescriptors).
    call(
        "POST",
        "/v1/models/registry",
        r#"{"provider_id":"claude","model_id":"claude-opus-5-6","capabilities":{"supports_reasoning_effort":true,"supported_effort_levels":["low","high"]}}"#,
    );
    call(
        "POST",
        "/v1/models/registry",
        r#"{"provider_id":"claude","model_id":"claude-sonnet-5-6","capabilities":{"supports_reasoning_effort":false}}"#,
    );

    let resp = discover(&ExplicitProbe, false, b"", Some(&store.registry), Utc::now());
    assert_eq!(resp.status, 200);
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    let providers = body["providers"].as_array().unwrap();
    let model_row = |prov: &str, id: &str| {
        providers
            .iter()
            .find(|p| p["provider"] == prov)
            .unwrap()["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == id)
            .unwrap()
            .clone()
    };

    // Pinned auto_ingested overrides win over explicit optionDescriptors.
    let pinned_opus = model_row("claudeAgent", "claude-opus-5-6");
    assert_eq!(pinned_opus["supported_effort_levels"], json!(["low", "high"]));
    assert_eq!(pinned_opus["default_effort"], "low");
    assert_eq!(pinned_opus["option_key"], "effort");
    assert!(pinned_opus.get("supports_reasoning_effort").is_none());
    assert!(pinned_opus.get("ultracode").is_none());

    let pinned_sonnet = model_row("claudeAgent", "claude-sonnet-5-6");
    assert_eq!(pinned_sonnet["supports_reasoning_effort"], json!(false));
    assert_eq!(pinned_sonnet["supported_effort_levels"], json!([]));
    assert!(pinned_sonnet.get("default_effort").is_none());
    assert!(pinned_sonnet.get("option_key").is_none());
    assert!(pinned_sonnet.get("ultracode").is_none());

    // User-custom overrides win over upstream thinking:false and explicit optionDescriptors.
    let custom_opus = model_row("claude", "claude-opus-5-6");
    assert!(custom_opus.get("supports_reasoning_effort").is_none());
    assert_eq!(custom_opus["supported_effort_levels"], json!(["low", "high"]));
    assert_eq!(custom_opus["default_effort"], "low");
    assert_eq!(custom_opus["option_key"], "effort");
    assert!(custom_opus.get("ultracode").is_none());

    let custom_sonnet = model_row("claude", "claude-sonnet-5-6");
    assert_eq!(custom_sonnet["supports_reasoning_effort"], json!(false));
    assert_eq!(custom_sonnet["supported_effort_levels"], json!([]));
    assert!(custom_sonnet.get("default_effort").is_none());
    assert!(custom_sonnet.get("option_key").is_none());
    assert!(custom_sonnet.get("ultracode").is_none());
}

#[test]
fn unrelated_pin_or_user_custom_preserves_upstream_thinking_false() {
    struct NegativeProbe;
    impl ModelCatalogProbe for NegativeProbe {
        fn providers(&self) -> Vec<String> {
            vec!["claudeAgent".into(), "claude".into()]
        }
        fn discover(&self, provider: &str, _refresh: bool) -> Option<ProviderDiscovery> {
            let models = match provider {
                "claudeAgent" => json!([
                    { "slug": "claude-opus-5-6", "capabilities": { "thinking": false } }
                ]),
                "claude" => json!([
                    { "slug": "claude-sonnet-5-6", "capabilities": { "thinking": false } }
                ]),
                _ => return None,
            };
            project_t3(
                provider,
                &json!({
                    "enabled": true, "installed": true, "status": "ready",
                    "checkedAt": "2026-12-07T10:00:00Z", "models": models
                }),
            )
        }
    }

    let store = crate::provider_ingest::CustomProviderStore::new(
        crate::storage::tests::temp_root("catalog-unrelated-pin-negative"),
    );
    let empty = json!({});
    let snap = Snapshot { status: &empty, providers: &empty };
    let token = BearerToken::new("test-secret-token-0123456789abcdef01").unwrap();
    let call = |method: &str, path: &str, body: &str| {
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\
             Authorization: Bearer test-secret-token-0123456789abcdef01\r\n\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let res = crate::http::route_with_custom_providers(
            req.as_bytes(), &snap, Some(&store), None, None, Some(&token), Utc::now(),
        );
        assert_eq!(res.status, 200, "{method} {path}: {}", String::from_utf8_lossy(&res.body));
    };

    // Pinned auto_ingested model with only supports_tools: true (no reasoning/effort override).
    store
        .registry
        .ingest_discovered_models(
            "claudeAgent",
            [("claude-opus-5-6", crate::model_registry::Capabilities::default())],
            Utc::now(),
        )
        .unwrap();
    call(
        "PUT",
        "/v1/models/registry/claude-opus-5-6?provider_id=claudeAgent",
        r#"{"capabilities":{"supports_tools":true},"pinned_by_user":true}"#,
    );

    // User-custom model with only supports_tools: true (no reasoning/effort override).
    call(
        "POST",
        "/v1/models/registry",
        r#"{"provider_id":"claude","model_id":"claude-sonnet-5-6","capabilities":{"supports_tools":true}}"#,
    );

    let resp = discover(&NegativeProbe, false, b"", Some(&store.registry), Utc::now());
    assert_eq!(resp.status, 200);
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    let providers = body["providers"].as_array().unwrap();
    for (prov, id) in [
        ("claudeAgent", "claude-opus-5-6"),
        ("claude", "claude-sonnet-5-6"),
    ] {
        let row = providers
            .iter()
            .find(|p| p["provider"] == prov)
            .unwrap()["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == id)
            .unwrap();
        assert_eq!(row["supports_reasoning_effort"], json!(false), "{prov}:{id}");
        assert_eq!(row["supported_effort_levels"], json!([]), "{prov}:{id}");
        assert!(row.get("default_effort").is_none(), "{prov}:{id}");
        assert!(row.get("option_key").is_none(), "{prov}:{id}");
        assert!(row.get("ultracode").is_none(), "{prov}:{id}");
    }
}

#[test]
fn hintless_rediscovery_preserves_disabled_reasoning_for_non_56_unpinned_models() {
    struct HintlessOtherProbe(bool);
    impl ModelCatalogProbe for HintlessOtherProbe {
        fn providers(&self) -> Vec<String> {
            vec!["claudeAgent".into(), "codex".into()]
        }
        fn discover(&self, provider: &str, _refresh: bool) -> Option<ProviderDiscovery> {
            let models = match provider {
                "claudeAgent" => json!([{ "slug": "claude-opus-5-5" }]),
                "codex" if self.0 => json!([{"slug":"gpt-6.3-astra","capabilities":{"reasoning_effort":true}}]),
                "codex" => json!([{ "slug": "gpt-6.3-astra" }]),
                _ => return None,
            };
            project_t3(
                provider,
                &json!({
                    "enabled": true, "installed": true, "status": "ready",
                    "checkedAt": "2026-12-07T10:00:00Z", "models": models
                }),
            )
        }
    }

    let root = crate::storage::tests::temp_root("catalog-hintless-non56");
    let registry = crate::model_registry::ModelRegistry::new(root);
    let disabled = crate::model_registry::Capabilities {
        supports_reasoning_effort: Some(false),
        ..Default::default()
    };
    registry
        .ingest_discovered_models("claudeAgent", [("claude-opus-5-5", disabled.clone())], Utc::now())
        .unwrap();
    registry
        .ingest_discovered_models("codex", [("gpt-6.3-astra", disabled)], Utc::now())
        .unwrap();

    let resp = discover(&HintlessOtherProbe(false), false, b"", Some(&registry), Utc::now());
    assert_eq!(resp.status, 200);
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    let providers = body["providers"].as_array().unwrap();
    for (prov, id) in [
        ("claudeAgent", "claude-opus-5-5"),
        ("codex", "gpt-6.3-astra"),
    ] {
        let row = providers
            .iter()
            .find(|p| p["provider"] == prov)
            .unwrap()["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == id)
            .unwrap();
        assert_eq!(row["supports_reasoning_effort"], json!(false), "{prov}:{id}");
        assert_eq!(row["supported_effort_levels"], json!([]), "{prov}:{id}");
        assert!(row.get("default_effort").is_none(), "{prov}:{id}");
        assert!(row.get("option_key").is_none(), "{prov}:{id}");
        assert!(row.get("ultracode").is_none(), "{prov}:{id}");
    }

    let registry = crate::model_registry::ModelRegistry::new(crate::storage::tests::temp_root("astra-efforts"));
    let caps = crate::model_registry::Capabilities {
        supported_effort_levels: Some(vec!["low".into(), "medium".into()]),
        ..Default::default()
    };
    registry.ingest_discovered_models("codex", [("gpt-6.3-astra", caps)], Utc::now()).unwrap();
    let resp = discover(&HintlessOtherProbe(true), false, b"", Some(&registry), Utc::now());
    assert_eq!(resp.status, 200);
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    let codex = body["providers"].as_array().unwrap().iter().find(|p| p["provider"] == "codex").unwrap();
    assert_eq!(codex["models"][0]["supported_effort_levels"], json!(["low", "medium"]));
}
