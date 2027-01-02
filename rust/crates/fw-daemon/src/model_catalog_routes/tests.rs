use super::*;
use crate::http::{BearerToken, Snapshot, route_with_auth};
use std::cell::RefCell;
use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

#[test]
fn helium_catalog_defaults() {
    let model = build_model(&Value::Null, "gemini-helium", "", [], None).unwrap();
    assert_eq!(model.label, "Gemini Helium");
    assert_eq!(model.supported_effort_levels, ["low", "medium", "high", "xhigh"]);
    let mut row = json!(model);
    crate::model_registry::apply_model_options(&model.id, &mut row);
    assert_eq!(row["default_effort"], "high");
}

#[test]
fn carbon_catalog_and_registry_limit_thought_level() {
    let discovery = project_t3(&json!({
        "enabled": true, "installed": true, "status": "ready",
        "checkedAt": "2026-12-07T10:00:00Z",
        "models": [{"slug": "gemini-4-carbon", "capabilities": {
            "optionDescriptors": [{"id": "thought_level", "options": [{"id": "xhigh"}]}]
        }}]
    })).unwrap();
    let model = &discovery.models[0];
    assert_eq!(model.label, "Gemini 4 Carbon");
    assert!(model.supported_effort_levels.is_empty());
    assert_eq!(model.raw_observed_efforts, Some(vec!["xhigh".to_owned()]));
    let mut row = json!(model);
    crate::model_registry::apply_model_options(&model.id, &mut row);
    assert_eq!(row["default_effort"], "high");
    assert_eq!(row["option_key"], "thought_level");
}

#[test]
fn helium_and_carbon_drift_uses_raw_observed_efforts_while_api_stays_capped() {
    struct AntigravityRawProbe;
    impl ModelCatalogProbe for AntigravityRawProbe {
        fn providers(&self) -> Vec<String> {
            vec!["antigravity".into()]
        }
        fn discover(&self, provider: &str, _refresh: bool) -> Option<ProviderDiscovery> {
            if provider != "antigravity" {
                return None;
            }
            project_t3(&json!({
                "enabled": true,
                "installed": true,
                "status": "ready",
                "checkedAt": "2026-12-21T10:00:00Z",
                "models": [
                    {
                        "slug": "gemini-4-carbon",
                        "name": "Gemini 4 Carbon",
                        "capabilities": {
                            "optionDescriptors": [{
                                "id": "thought_level",
                                "options": [
                                    {"id": "low"},
                                    {"id": "medium"},
                                    {"id": "high"},
                                    {"id": "xhigh"}
                                ]
                            }]
                        }
                    },
                    {
                        "slug": "gemini-helium",
                        "name": "Gemini Helium",
                        "capabilities": {
                            "optionDescriptors": [{
                                "id": "thought_level",
                                "options": [
                                    {"id": "low"},
                                    {"id": "medium"},
                                    {"id": "high"},
                                    {"id": "xhigh"},
                                    {"id": "ultracode"}
                                ]
                            }]
                        }
                    }
                ]
            }))
        }
    }

    let root = crate::storage::tests::temp_root("catalog-raw-vs-capped");
    let drift = crate::model_drift::ModelDriftStore::new(&root);
    let resp = discover_with_drift(
        &AntigravityRawProbe,
        false,
        b"",
        None,
        Some(&drift),
        None,
        Utc::now(),
    );
    assert_eq!(resp.status, 200);

    // Public catalog response retains execution caps for both Carbon and Helium.
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    let models = body["providers"][0]["models"].as_array().unwrap();
    let carbon_row = models.iter().find(|m| m["id"] == "gemini-4-carbon").unwrap();
    assert_eq!(carbon_row["supported_effort_levels"], json!(["low", "medium", "high"]));
    let helium_row = models.iter().find(|m| m["id"] == "gemini-helium").unwrap();
    assert_eq!(helium_row["supported_effort_levels"], json!(["low", "medium", "high", "xhigh"]));

    // Drift detection saw raw advertised tiers and flagged both newly advertised tiers.
    let alerts = drift.unacknowledged_catalog_drift().unwrap();
    assert_eq!(alerts.len(), 2);
    let carbon_alert = alerts.iter().find(|a| a.model_id == "gemini-4-carbon").unwrap();
    assert_eq!(carbon_alert.kind, crate::model_drift::CatalogDriftKind::SchemaChanged);
    assert_eq!(carbon_alert.missing_efforts, vec!["xhigh"]);
    let helium_alert = alerts.iter().find(|a| a.model_id == "gemini-helium").unwrap();
    assert_eq!(helium_alert.kind, crate::model_drift::CatalogDriftKind::SchemaChanged);
    assert_eq!(helium_alert.missing_efforts, vec!["ultracode"]);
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
        let mut d = project_t3(&json!({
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
            "sundowned": false, "superseded_by": null,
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
        assert!(project_t3(&record).is_none(), "{record}");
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
                    sundowned: false, superseded_by: None,
                        capabilities: Default::default(),
                        option_keys: Vec::new(),
                        raw_observed_efforts: None,
                        id: "gemini-4-blocked".to_owned(),
                        label: "Blocked".to_owned(),
                        supported_effort_levels: vec!["high".to_owned()],
                        tier: Some("flagship".to_owned()),
                    },
                    DiscoveredModel {
                    sundowned: false, superseded_by: None,
                        capabilities: Default::default(),
                        option_keys: Vec::new(),
                        raw_observed_efforts: None,
                        id: "gemini-4-neon".to_owned(),
                        label: "Allowed".to_owned(),
                        supported_effort_levels: vec!["medium".to_owned()],
                        tier: Some("standard".to_owned()),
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
        runtime_models(&json!({"models":[{"name":"example:7b"}]}))[0].id,
        "example:7b"
    );
    assert_eq!(
        runtime_models(&json!({"data":[{"id":"example"},{"id":"gemini-4-blocked"}]})).len(),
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
    let unsafe_id = "../caches/work-API";
    assert!(T3QuotaConfig::from_config(&json!({
        "t3_provider_instance_ids": {"codex_api": unsafe_id}
    })).is_err());
    // Also exercise discovery with a programmatically constructed configuration.
    probe.t3_quota.provider_instance_ids.insert("codex_api".into(), unsafe_id.into());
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
            "sundowned": false, "superseded_by": null,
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
        status: &status.into(),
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
    let dir = crate::storage::tests::TempDir::new("model-refresh");
    let store = crate::toggles::ToggleStore::new(dir.path());
    let bad_resp = crate::http::route_with_toggles(bad_req.as_bytes(), &snap, Some(&store), None, Utc::now());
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
fn codex_admission_combines_reasoning_levels_in_either_cache_order() {
    use crate::dispatch_eval::{ASTRA_MODEL, ProviderKind, effort_matrix};
    let tmp = crate::storage::tests::TempDir::new("codex-combined-offers");
    let caches = tmp.path().join("t3/caches");
    let codex = tmp.path().join("codex");
    fs::create_dir_all(&caches).unwrap();
    fs::create_dir_all(&codex).unwrap();
    let probe = LocalProbe::new(tmp.path().join("t3"), codex.clone());
    let early = "2026-12-07T10:00:00Z";
    let late = "2026-12-07T12:00:00Z";
    for (t3_at, codex_at) in [(early, late), (late, early)] {
        for (t3_level, codex_level) in [("persistent", "high"), ("high", "persistent")] {
            let t3 = json!({
                "enabled":true, "installed":true, "status":"ready", "checkedAt":t3_at,
                "models":[{"slug":ASTRA_MODEL,"capabilities":{"optionDescriptors":[{
                    "id":"reasoningEffort","options":[{"id":"medium"},{"id":t3_level}]
                }]}}]
            });
            let native = json!({"fetched_at":codex_at, "models":[{
                "slug":ASTRA_MODEL, "visibility":"list",
                "supported_reasoning_levels":[{"effort":"medium"},{"effort":codex_level}]
            }]});
            fs::write(caches.join("codex.json"), t3.to_string()).unwrap();
            fs::write(codex.join("models_cache.json"), native.to_string()).unwrap();
            let found = probe.discover("codex", false).unwrap();
            assert_eq!(found.fetched_at, late.parse::<DateTime<Utc>>().unwrap());
            assert_eq!(found.models[0].supported_effort_levels.len(), 3);
            effort_matrix::with_catalog(ProviderKind::Codex, found, || {
                let admits = |level| effort_matrix::offers_level(
                    &Value::Null, ProviderKind::Codex, ASTRA_MODEL, Some(level),
                );
                assert!(admits("persistent") && admits("high") && admits("medium"));
                assert!(!admits("low"));
            });
        }
    }
}

#[test]
fn codex_catalog_survives_a_missing_t3_record_only() {
    let tmp = crate::storage::tests::TempDir::new("codex-only-catalog");
    let (caches, codex) = (tmp.path().join("t3/caches"), tmp.path().join("codex"));
    fs::create_dir_all(&caches).unwrap();
    fs::create_dir_all(&codex).unwrap();
    let probe = LocalProbe::new(tmp.path().join("t3"), codex.clone());
    // Neither source exists. No default model may be invented.
    assert!(probe.discover("codex", false).is_none());
    fs::write(
        codex.join("models_cache.json"),
        json!({"fetched_at":"2026-12-07T11:00:00Z","models":[
            {"slug":"gpt-6.1-terra","visibility":"list"}]})
        .to_string(),
    )
    .unwrap();
    let found = probe.discover("codex", false).unwrap();
    assert_eq!(found.models[0].id, "gpt-6.1-terra");
    // The fallback is Codex only.
    assert!(probe.discover("claudeAgent", false).is_none());
    // A record that exists and is not ready or belongs elsewhere still refuses.
    for record in [
        json!({"enabled":false,"installed":true,"status":"ready","checkedAt":"2026-12-07T10:00:00Z","models":[{"slug":"x"}]}),
        json!({"instanceId":"other","enabled":true,"installed":true,"status":"ready","checkedAt":"2026-12-07T10:00:00Z","models":[{"slug":"x"}]}),
    ] {
        fs::write(caches.join("codex.json"), record.to_string()).unwrap();
        assert!(probe.discover("codex", false).is_none());
    }
    fs::write(caches.join("codex.json"), "{").unwrap();
    assert!(probe.discover("codex", false).is_none());
}
