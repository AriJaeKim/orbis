use super::*;
use crate::http::{BearerToken, Snapshot, route_with_auth};
use std::cell::RefCell;
use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

#[test]
fn claude_56_catalog_defaults_include_efforts_and_ultracode() {
    for (id, expected_label) in [
        ("claude-opus-5-6", "Claude Opus 5.6"),
        ("claude-sonnet-5-6", "Claude Sonnet 5.6"),
    ] {
        let model = build_model("claudeAgent", &Value::Null, id, "", [], None).unwrap();
        assert_eq!(model.label, expected_label);
        assert_eq!(
            model.supported_effort_levels,
            ["low", "medium", "high", "xhigh", "max", "ultrathink"]
        );
        let mut row = json!(model);
        crate::model_registry::apply_model_options(
            "claudeAgent",
            &model.id,
            &model.capabilities,
            &mut row,
        );
        assert_eq!(row["default_effort"], "medium");
        assert_eq!(row["option_key"], "effort");
        assert_eq!(row["ultracode"], json!([false, true]));
    }
}

#[test]
fn claude_56_catalog_and_registry_preserve_restrictions_and_scope_to_claude_providers() {
    struct ScopedProbe;
    impl ModelCatalogProbe for ScopedProbe {
        fn providers(&self) -> Vec<String> {
            vec![
                "claudeAgent".into(),
                "claude".into(),
                "anthropic".into(),
                "openrouter".into(),
            ]
        }

        fn discover(&self, provider: &str, _refresh: bool) -> Option<ProviderDiscovery> {
            match provider {
                // Restricted explicit effort list on Opus 5.6 + thinking:false on Sonnet 5.6
                "claudeAgent" => project_t3(
                    provider,
                    &json!({
                        "enabled": true,
                        "installed": true,
                        "status": "ready",
                        "checkedAt": "2026-12-07T10:00:00Z",
                        "models": [
                            {
                                "slug": "claude-opus-5-6",
                                "capabilities": {
                                    "optionDescriptors": [{
                                        "id": "effort",
                                        "options": [{"id": "low"}, {"id": "medium"}, {"id": "high"}]
                                    }]
                                }
                            },
                            {
                                "slug": "claude-sonnet-5-6",
                                "capabilities": { "thinking": false }
                            }
                        ]
                    }),
                ),
                // Absent capability info on Claude provider gets full CLAUDE_56_EFFORTS defaults
                "claude" => project_t3(
                    provider,
                    &json!({
                        "enabled": true,
                        "installed": true,
                        "status": "ready",
                        "checkedAt": "2026-12-07T10:00:00Z",
                        "models": [{ "slug": "claude-opus-5-6" }]
                    }),
                ),
                // Explicit thinking:false via anthropic provider
                "anthropic" => project_t3(
                    provider,
                    &json!({
                        "enabled": true,
                        "installed": true,
                        "status": "ready",
                        "checkedAt": "2026-12-07T10:00:00Z",
                        "models": [{
                            "slug": "claude-opus-5-6",
                            "capabilities": { "thinking": false }
                        }]
                    }),
                ),
                // Non-Claude provider advertising claude-opus-5-6 must not get Claude-only overrides
                "openrouter" => project_t3(
                    provider,
                    &json!({
                        "enabled": true,
                        "installed": true,
                        "status": "ready",
                        "checkedAt": "2026-12-07T10:00:00Z",
                        "models": [{
                            "slug": "claude-opus-5-6",
                            "name": "OpenRouter Opus 5.6"
                        }]
                    }),
                ),
                _ => None,
            }
        }
    }

    let root = crate::storage::tests::temp_root("catalog-claude-56-scope");
    let registry = crate::model_registry::ModelRegistry::new(root);
    let resp = discover(&ScopedProbe, false, b"", Some(&registry), Utc::now());
    assert_eq!(resp.status, 200);
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    let providers = body["providers"].as_array().unwrap();

    // (a) Explicit restricted effort list and thinking:false preserved in /v1/models/catalog
    let claude_agent = providers
        .iter()
        .find(|p| p["provider"] == "claudeAgent")
        .unwrap();
    let ca_models = claude_agent["models"].as_array().unwrap();
    let ca_opus = ca_models.iter().find(|m| m["id"] == "claude-opus-5-6").unwrap();
    assert_eq!(ca_opus["label"], "Claude Opus 5.6");
    assert_eq!(
        ca_opus["supported_effort_levels"],
        json!(["low", "medium", "high"])
    );
    assert_eq!(ca_opus["default_effort"], "medium");
    assert_eq!(ca_opus["option_key"], "effort");
    assert_eq!(ca_opus["ultracode"], json!([false, true]));

    let ca_sonnet = ca_models
        .iter()
        .find(|m| m["id"] == "claude-sonnet-5-6")
        .unwrap();
    assert_eq!(ca_sonnet["label"], "Claude Sonnet 5.6");
    assert_eq!(ca_sonnet["supported_effort_levels"], json!([]));
    assert_eq!(ca_sonnet["supports_reasoning_effort"], json!(false));
    assert!(ca_sonnet.get("option_key").is_none());
    assert!(ca_sonnet.get("ultracode").is_none());

    // Contradictory thinking:false + explicit optionDescriptors must still clear efforts and emit supports_reasoning_effort:false
    let contradictory = project_t3(
        "claudeAgent_2",
        &json!({
            "enabled": true,
            "installed": true,
            "status": "ready",
            "checkedAt": "2026-12-07T10:00:00Z",
            "models": [{
                "slug": "claude-opus-5-6",
                "capabilities": {
                    "thinking": false,
                    "optionDescriptors": [{
                        "id": "effort",
                        "options": [{"id": "low"}, {"id": "high"}]
                    }]
                }
            }]
        }),
    )
    .unwrap();
    assert_eq!(contradictory.models[0].label, "Claude Opus 5.6");
    assert!(contradictory.models[0].supported_effort_levels.is_empty());
    assert_eq!(contradictory.models[0].supports_reasoning_effort, Some(false));
    assert_eq!(contradictory.models[0].capabilities.supported_effort_levels, None);

    // (b) Absent capability info on Claude provider gets full CLAUDE_56_EFFORTS + options
    let claude = providers.iter().find(|p| p["provider"] == "claude").unwrap();
    let c_opus = &claude["models"][0];
    assert_eq!(c_opus["label"], "Claude Opus 5.6");
    assert_eq!(
        c_opus["supported_effort_levels"],
        json!(fw_core::direct_cli_runner::CLAUDE_56_EFFORTS)
    );
    assert_eq!(c_opus["default_effort"], "medium");
    assert_eq!(c_opus["option_key"], "effort");
    assert_eq!(c_opus["ultracode"], json!([false, true]));

    // (a2) thinking:false on anthropic does not expose ultrathink
    let anthropic = providers
        .iter()
        .find(|p| p["provider"] == "anthropic")
        .unwrap();
    assert_eq!(anthropic["models"][0]["supported_effort_levels"], json!([]));
    assert!(anthropic["models"][0].get("ultracode").is_none());

    // (c) Non-Claude provider advertising claude-opus-5-6 does not get Claude-only overrides
    let openrouter = providers
        .iter()
        .find(|p| p["provider"] == "openrouter")
        .unwrap();
    let or_opus = &openrouter["models"][0];
    assert_eq!(or_opus["label"], "OpenRouter Opus 5.6");
    assert_eq!(or_opus["supported_effort_levels"], json!([]));
    assert!(or_opus.get("default_effort").is_none());
    assert!(or_opus.get("option_key").is_none());
    assert!(or_opus.get("ultracode").is_none());

    // Verify end-to-end preservation in ModelRegistry views
    let stored = registry.list().unwrap();
    let view_for = |provider: &str, model_id: &str| {
        stored
            .iter()
            .find(|m| m.provider_id == provider && m.model_id == model_id)
            .unwrap()
            .view()
    };

    let reg_ca_opus = view_for("claudeAgent", "claude-opus-5-6");
    assert_eq!(
        reg_ca_opus["supported_effort_levels"],
        json!(["low", "medium", "high"])
    );
    assert_eq!(reg_ca_opus["option_key"], "effort");
    assert_eq!(reg_ca_opus["ultracode"], json!([false, true]));

    let reg_ca_sonnet = view_for("claudeAgent", "claude-sonnet-5-6");
    assert!(reg_ca_sonnet.get("supported_effort_levels").is_none());
    assert!(reg_ca_sonnet.get("ultracode").is_none());

    let reg_claude_opus = view_for("claude", "claude-opus-5-6");
    assert_eq!(
        reg_claude_opus["supported_effort_levels"],
        json!(fw_core::direct_cli_runner::CLAUDE_56_EFFORTS)
    );
    assert_eq!(reg_claude_opus["default_effort"], "medium");
    assert_eq!(reg_claude_opus["option_key"], "effort");
    assert_eq!(reg_claude_opus["ultracode"], json!([false, true]));

    let reg_or_opus = view_for("openrouter", "claude-opus-5-6");
    assert!(reg_or_opus.get("supported_effort_levels").is_none());
    assert!(reg_or_opus.get("default_effort").is_none());
    assert!(reg_or_opus.get("option_key").is_none());
    assert!(reg_or_opus.get("ultracode").is_none());
}

#[test]
fn helium_catalog_defaults() {
    let model = build_model("antigravity", &Value::Null, "gemini-helium", "", [], None).unwrap();
    assert_eq!(model.label, "Gemini Helium");
    assert_eq!(model.supported_effort_levels, ["low", "medium", "high", "xhigh"]);
    let mut row = json!(model);
    crate::model_registry::apply_model_options(
        "antigravity",
        &model.id,
        &model.capabilities,
        &mut row,
    );
    assert_eq!(row["default_effort"], "high");

    for (id, expected_label) in [
        ("gemini-helium", "Gemini Helium"),
        ("gemini-4-carbon", "Gemini 4 Carbon"),
    ] {
        let disabled_item = json!({
            "slug": id,
            "capabilities": { "supports_reasoning_effort": false }
        });
        let disabled = build_model("antigravity", &disabled_item, id, "", [], None).unwrap();
        assert_eq!(disabled.label, expected_label, "{id}");
        assert!(disabled.supported_effort_levels.is_empty(), "{id}");
        assert_eq!(disabled.supports_reasoning_effort, Some(false), "{id}");
        let mut disabled_row = json!(disabled);
        crate::model_registry::apply_model_options(
            "antigravity",
            &disabled.id,
            &disabled.capabilities,
            &mut disabled_row,
        );
        assert_eq!(disabled_row["label"], expected_label, "{id}");
        assert_eq!(disabled_row["supported_effort_levels"], json!([]), "{id}");
        assert_eq!(disabled_row["supports_reasoning_effort"], json!(false), "{id}");
        assert!(disabled_row.get("default_effort").is_none(), "{id}");
        assert!(disabled_row.get("option_key").is_none(), "{id}");
    }
}

#[test]
fn carbon_catalog_and_registry_limit_thought_level() {
    let discovery = project_t3("antigravity", &json!({
        "enabled": true, "installed": true, "status": "ready",
        "checkedAt": "2026-12-07T10:00:00Z",
        "models": [{"slug": "gemini-4-carbon", "capabilities": {
            "optionDescriptors": [{"id": "thought_level", "options": [{"id": "xhigh"}]}]
        }}]
    })).unwrap();
    let model = &discovery.models[0];
    assert_eq!(model.label, "Gemini 4 Carbon");
    assert_eq!(model.supported_effort_levels, ["low", "medium", "high"]);
    let mut row = json!(model);
    crate::model_registry::apply_model_options(
        "antigravity",
        &model.id,
        &model.capabilities,
        &mut row,
    );
    assert_eq!(row["default_effort"], "high");
    assert_eq!(row["option_key"], "thought_level");
}

#[derive(Default)]
struct FakeProbe(RefCell<Vec<String>>);

impl ModelCatalogProbe for FakeProbe {
    fn discover(&self, provider: &str, refresh: bool) -> Option<ProviderDiscovery> {
        if refresh {
            self.0.borrow_mut().push(provider.to_owned());
        }
        if provider != "codex" {
            return None;
        }
        let mut d = project_t3(provider, &json!({
            "enabled": true,
            "installed": true,
            "status": "ready",
            "checkedAt": "2026-12-07T10:00:00Z",
            "models": [
                {"slug": "models/Gemini-4-Blocked"},
                {"slug": "google/gemini-4-blocked:latest"},
                {
                    "slug": "observed",
                    "name": "Observed",
                    "tier": "high",
                    "context_window": 123456,
                    "capabilities": {
                        "optionDescriptors": [
                            {"id": "reasoningEffort", "options": [{"id": "medium"}, {"id": "medium"}, {"id": "high"}]}
                        ]
                    }
                }
            ]
        }))?;
        d.live = refresh;
        Some(d)
    }
}

#[test]
fn single_refresh_projects_only_discovered_allowed_models() {
    let probe = FakeProbe::default();
    let response = handle_request(&probe, true, br#"{"provider":"codex"}"#);
    assert_eq!(response.status, 200);
    assert_eq!(&*probe.0.borrow(), &["codex"]);
    let body: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(body["schema_version"], SCHEMA_VERSION);
    let entries = body["providers"].as_array().unwrap();
    let codex = entries.iter().find(|p| p["provider"] == "codex").unwrap();
    assert_eq!(codex["available"], true);
    assert_eq!(codex["source"], "live_probe");
    assert_eq!(
        codex["models"],
        json!([{
            "id": "observed",
            "label": "Observed",
            "tier": "high",
            "supported_effort_levels": ["medium", "high"]
        }])
    );
    assert_eq!(
        entries[0],
        json!({
            "provider": "antigravity",
            "available": false,
            "source": "unavailable",
            "fetched_at": null,
            "models": []
        })
    );
}

#[test]
fn all_refresh_and_cache_read() {
    let probe = FakeProbe::default();
    let refresh_resp = handle_request(&probe, true, b"{}");
    assert_eq!(refresh_resp.status, 200);
    assert_eq!(&*probe.0.borrow(), PROVIDERS);

    probe.0.borrow_mut().clear();
    let empty_refresh = handle_request(&probe, true, b"");
    assert_eq!(empty_refresh.status, 200);
    assert_eq!(&*probe.0.borrow(), PROVIDERS);

    probe.0.borrow_mut().clear();
    let body: Value = serde_json::from_slice(&handle_request(&probe, false, b"").body).unwrap();
    assert!(probe.0.borrow().is_empty());
    assert!(
        body["providers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["source"] == "cached")
    );
}

#[test]
fn rejects_invalid_selection_before_probe() {
    let probe = FakeProbe::default();
    for body in [
        "{",
        "null",
        "[]",
        r#"{"provider":null}"#,
        r#"{"provider":"other"}"#,
        r#"{"extra":true}"#,
    ] {
        assert_eq!(
            handle_request(&probe, true, body.as_bytes()).status,
            400,
            "{body}"
        );
    }
    assert!(probe.0.borrow().is_empty());
}

#[test]
fn disabled_or_unauthenticated_provider_never_projects_advertised_models() {
    for record in [
        json!({"enabled": false, "installed": true, "status": "disabled", "models": [{"slug": "static"}], "checkedAt": "2026-12-07T10:00:00Z"}),
        json!({"enabled": true, "installed": false, "status": "ready", "models": [{"slug": "static"}], "checkedAt": "2026-12-07T10:00:00Z"}),
        json!({"enabled": true, "installed": true, "status": "error", "models": [{"slug": "static"}], "checkedAt": "2026-12-07T10:00:00Z"}),
        json!({"enabled": true, "installed": true, "status": "ready", "auth": {"status": "unauthenticated"}, "models": [{"slug": "static"}], "checkedAt": "2026-12-07T10:00:00Z"}),
    ] {
        assert!(project_t3("codex", &record).is_none(), "{record}");
    }
}

#[test]
fn denylist_enforced_even_if_custom_probe_returns_forbidden_model() {
    struct LeakyProbe;
    impl ModelCatalogProbe for LeakyProbe {
        fn discover(&self, provider: &str, _refresh: bool) -> Option<ProviderDiscovery> {
            if provider != "antigravity" {
                return None;
            }
            Some(ProviderDiscovery {
                models: vec![
                    DiscoveredModel {
                        capabilities: Default::default(),
                        id: "gemini-4-blocked".to_owned(),
                        label: "Blocked".to_owned(),
                        supported_effort_levels: vec!["high".to_owned()],
                        tier: Some("flagship".to_owned()),
                        supports_reasoning_effort: None,
                        inferred_effort_defaults: false,
                    },
                    DiscoveredModel {
                        capabilities: Default::default(),
                        id: "gemini-4-neon".to_owned(),
                        label: "Allowed".to_owned(),
                        supported_effort_levels: vec!["medium".to_owned()],
                        tier: Some("standard".to_owned()),
                        supports_reasoning_effort: None,
                        inferred_effort_defaults: false,
                    },
                ],
                fetched_at: "2026-12-07T10:00:00Z".parse().unwrap(),
                live: false,
            })
        }
    }

    let resp = handle_request(&LeakyProbe, false, b"");
    assert_eq!(resp.status, 200);
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    let ag = body["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["provider"] == "antigravity")
        .unwrap();
    let models = ag["models"].as_array().unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0]["id"], "gemini-4-neon");
}

#[test]
fn registry_overrides_local_defaults_without_probing_disabled_endpoints() {
    let urls = runtime_urls(&json!({
        "ollama":{"enabled":false},
        "custom":{"enabled":true,"auth_mode":"local","base_url":"http://localhost:9001/v1/"},
        "remote":{"enabled":true,"auth_mode":"subscription","base_url":"https://example.com"}
    }));
    assert!(!urls.contains_key("ollama"));
    assert!(!urls.contains_key("remote"));
    assert_eq!(urls["custom"], "http://localhost:9001/v1/models");
}

#[test]
fn runtime_formats_preserve_tags_and_filter_denied_models() {
    assert_eq!(
        runtime_models("ollama", &json!({"models":[{"name":"example:7b"}]}))[0].id,
        "example:7b"
    );
    assert_eq!(
        runtime_models("ollama", &json!({"data":[{"id":"example"},{"id":"gemini-4-blocked"}]})).len(),
        1
    );
}

#[test]
fn local_probe_reads_t3_and_codex_caches_from_disk() {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "fw-model-catalog-test-{}-{nonce}",
        std::process::id()
    ));
    let t3_caches = root.join("t3").join("caches");
    let codex_dir = root.join("codex");
    fs::create_dir_all(&t3_caches).unwrap();
    fs::create_dir_all(&codex_dir).unwrap();

    fs::write(
        t3_caches.join("codex.json"),
        serde_json::to_vec(&json!({
            "enabled": true,
            "installed": true,
            "status": "ready",
            "checkedAt": "2026-12-07T10:00:00Z",
            "models": [{"slug": "stale-codex", "name": "Stale Codex"}]
        }))
        .unwrap(),
    )
    .unwrap();

    fs::write(
        codex_dir.join("models_cache.json"),
        serde_json::to_vec(&json!({
            "fetched_at": "2026-12-07T11:00:00Z",
            "models": [
                {
                    "slug": "gpt-5.4",
                    "display_name": "GPT 5.4",
                    "visibility": "list",
                    "tier": "flagship",
                    "supported_reasoning_levels": [{"effort": "low"}, {"effort": "high"}]
                },
                {
                    "slug": "hidden-model",
                    "display_name": "Hidden",
                    "visibility": "hide"
                },
                {
                    "slug": "gemini-4-blocked",
                    "display_name": "Blocked",
                    "visibility": "list"
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    fs::write(
        t3_caches.join("codex_2.json"),
        serde_json::to_vec(&json!({
            "enabled": true, "installed": true, "status": "ready",
            "checkedAt": "2026-12-07T10:00:00Z",
            "models": [{"slug": "api-only", "name": "API model"}]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        t3_caches.join("extra_instance.json"),
        json!({
            "instanceId":"extra_instance","enabled":true,"installed":true,"status":"ready",
            "checkedAt":"2026-12-07T10:00:00Z","models":[{"slug":"extra-model"}]
        })
        .to_string(),
    )
    .unwrap();
    let mut probe = LocalProbe::new(root.join("t3"), codex_dir);
    let resp = handle_request(&probe, false, b"");
    probe.t3_quota = T3QuotaConfig::from_config(&json!({
        "t3_provider_instance_ids": {"codex_api": "work-API"}
    }))
    .unwrap();
    assert!(probe.discover("codex_api", false).is_none());
    fs::rename(
        t3_caches.join("codex_2.json"),
        t3_caches.join("work-API.json"),
    )
    .unwrap();
    assert!(probe.discover("codex_api", false).is_some());
    probe.t3_quota = T3QuotaConfig::from_config(&json!({
        "t3_provider_instance_ids": {"codex_api": "../caches/work-API"}
    }))
    .unwrap();
    assert!(probe.discover("codex_api", false).is_none());
    let _ = fs::remove_dir_all(&root);

    assert_eq!(resp.status, 200);
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    let entries = body["providers"].as_array().unwrap();
    let codex = entries.iter().find(|p| p["provider"] == "codex").unwrap();
    assert!(
        entries
            .iter()
            .any(|p| p["provider"] == "extra_instance" && p["models"][0]["id"] == "extra-model")
    );
    assert_eq!(codex["available"], true);
    assert_eq!(codex["source"], "cached");
    let api = entries
        .iter()
        .find(|p| p["provider"] == "codex_api")
        .unwrap();
    assert_eq!(api["models"][0]["id"], "api-only");
    assert_eq!(codex["fetched_at"], "2026-12-07T11:00:00Z");
    assert_eq!(
        codex["models"],
        json!([{
            "id": "gpt-5.4",
            "label": "GPT 5.4",
            "supported_effort_levels": ["low", "high"],
            "tier": "flagship"
        }])
    );
    let claude = entries
        .iter()
        .find(|p| p["provider"] == "claudeAgent")
        .unwrap();
    assert_eq!(claude["available"], false);
    assert_eq!(claude["source"], "unavailable");
    assert_eq!(claude["models"], json!([]));
}

#[test]
fn http_routes_enforce_methods_auth_and_body_limits() {
    let status = json!({});
    let providers = json!({});
    let snap = Snapshot {
        status: &status,
        providers: &providers,
    };
    let token = BearerToken::new("test-secret-token-0123456789abcdef01").unwrap();

    // Auth required when token is configured
    let unauth = route_with_auth(
        b"GET /v1/models/catalog HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        &snap,
        Some(&token),
    );
    assert_eq!(unauth.status, 401);

    // Method enforcement on /v1/models/catalog and /v1/models/refresh
    let wrong_catalog = route_with_auth(
        b"POST /v1/models/catalog HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\n\r\n",
        &snap,
        None,
    );
    assert_eq!(wrong_catalog.status, 405);

    let wrong_refresh = route_with_auth(
        b"GET /v1/models/refresh HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        &snap,
        None,
    );
    assert_eq!(wrong_refresh.status, 405);

    // Oversized POST body rejected before handler
    let oversized = format!(
        "POST /v1/models/refresh HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n",
        MAX_MODEL_REFRESH_BODY_BYTES + 1
    );
    let too_large = route_with_auth(oversized.as_bytes(), &snap, None);
    assert_eq!(too_large.status, 413);

    // Invalid selection returns 400 through HTTP router
    let bad_body = br#"{"provider":"unknown"}"#;
    let bad_req = format!(
        "POST /v1/models/refresh HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n{}",
        bad_body.len(),
        std::str::from_utf8(bad_body).unwrap()
    );
    let bad_resp = route_with_auth(bad_req.as_bytes(), &snap, None);
    assert_eq!(bad_resp.status, 400);

    // HEAD /v1/models/catalog succeeds with empty body
    let head_resp = route_with_auth(
        b"HEAD /v1/models/catalog HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer test-secret-token-0123456789abcdef01\r\n\r\n",
        &snap,
        Some(&token),
    );
    assert_eq!(head_resp.status, 200);
    assert!(head_resp.body.is_empty());
}

#[test]
fn model_registry_receives_only_allowed_catalog_entries() {
    let root = crate::storage::tests::temp_root("catalog-registry");
    let r = crate::model_registry::ModelRegistry::new(root);
    let response = discover(&FakeProbe::default(), false, b"", Some(&r), Utc::now());
    assert_eq!(response.status, 200);
    let rows = r.list().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].model_id, "observed");
    assert_eq!(rows[0].probe_status, crate::model_registry::Status::Observed);
    assert_eq!(rows[0].capabilities.context_window_tokens, Some(123456));
    assert_eq!(rows[0].capabilities.supports_tools, None);
    assert_eq!(rows[0].efficiency_profile.sample_count, 0);
    assert_eq!(rows[0].efficiency_profile.cache_hit_rate, None);
    assert_eq!(rows[0].capabilities.supports_reasoning_effort, Some(true));
}

#[test]
fn invalid_provider_reports_failure_but_keeps_other_discoveries() {
    struct Mixed;
    impl ModelCatalogProbe for Mixed {
        fn providers(&self) -> Vec<String> {
            vec!["first".into(), "invalid provider".into(), "last".into()]
        }

        fn discover(&self, _: &str, refresh: bool) -> Option<ProviderDiscovery> {
            FakeProbe::default().discover("codex", refresh)
        }
    }
    let root = crate::storage::tests::temp_root("catalog-partial");
    let registry = crate::model_registry::ModelRegistry::new(root);
    assert_eq!(discover(&Mixed, false, b"", Some(&registry), Utc::now()).status, 503);
    let rows = registry.list().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().any(|row| row.provider_id == "first"));
    assert!(rows.iter().any(|row| row.provider_id == "last"));
}

#[test]
fn refresh_reaps_on_success_failure_and_timeout() {
    let run = |arg: &str, timeout| {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.arg(arg).stdout(Stdio::null()).stderr(Stdio::null());
        refresh_succeeded(&mut cmd, timeout)
    };
    assert!(run("--list", REFRESH_PROBE_TIMEOUT));
    assert!(!run("--invalid-test-option", REFRESH_PROBE_TIMEOUT));
    assert!(!run("--list", Duration::ZERO));
}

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

        // Explicit upstream effort lists stay non-inferred and update unpinned rows only.
        assert_eq!(discover(&GeminiProbe(true), false, b"", Some(&store.registry), Utc::now()).status, 200);
        let after = store.registry.list().unwrap();
        for (id, efforts) in [
            ("gemini-4-carbon", vec!["low".into(), "medium".into(), "high".into()]),
            ("gemini-helium", vec!["low".into(), "medium".into(), "high".into(), "xhigh".into()]),
        ] {
            let reg = after.iter().find(|m| m.provider_id == "antigravity" && m.model_id == id).unwrap();
            assert_eq!(reg.capabilities.supports_reasoning_effort, Some(!pinned), "{id}");
            assert_eq!(reg.capabilities.supported_effort_levels, (!pinned).then_some(efforts), "{id}");
        }
    }
}
