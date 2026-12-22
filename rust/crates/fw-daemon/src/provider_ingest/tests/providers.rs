use super::*;
use fw_core::secrets::REDACTED;

#[test]
fn crud_persistence_and_atomic_reload() {
    let dir = temp_root("fw-custom-providers-crud");
    let store = CustomProviderStore::new(&dir);
    let secrets: Arc<dyn SecretLookup> =
        Arc::new(MapSecretLookup::default().with("GROQ_API_KEY", "gsk_supersecretvalue1234567890"));
    let status = json!({});
    let providers = json!({});
    let snap = Snapshot {
        status: &status,
        providers: &providers,
    };
    let tok = bearer();

    // 1. Initial GET is empty.
    let resp = route_with_custom_providers(
        &http_req("GET", CUSTOM_PROVIDERS_PATH, None, Some(TEST_TOKEN)),
        &snap,
        Some(&store),
        None,
        Some(&secrets),
        Some(&tok),
        fixed_now(),
    );
    assert_eq!(resp.status, 200);
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(body["count"], 0);
    assert_eq!(body["providers"], json!([]));

    // 2. POST creates a new custom provider (201).
    let create_payload = serde_json::to_vec(&json!({
        "id": "groq-main",
        "display_name": "Groq Cloud",
        "kind": "groq",
        "base_url": "https://api.groq.com/openai/v1/",
        "api_key_env": "GROQ_API_KEY",
        "default_model": "llama-3.3-70b-versatile"
    }))
    .unwrap();
    let resp = route_with_custom_providers(
        &http_req(
            "POST",
            CUSTOM_PROVIDERS_PATH,
            Some(&create_payload),
            Some(TEST_TOKEN),
        ),
        &snap,
        Some(&store),
        None,
        Some(&secrets),
        Some(&tok),
        fixed_now(),
    );
    assert_eq!(resp.status, 201);
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(body["created"], true);
    assert_eq!(body["provider"]["id"], "groq-main");
    assert_eq!(body["provider"]["kind"], "groq");
    assert_eq!(
        body["provider"]["base_url"],
        "https://api.groq.com/openai/v1"
    );
    assert_eq!(body["provider"]["api_key_env"], "GROQ_API_KEY");
    assert_eq!(body["provider"]["api_key_present"], true);
    assert_eq!(body["provider"]["api_key_status"], "redacted");

    // 3. Upsert updates existing provider (200) and persists across fresh store instance.
    let update_payload = serde_json::to_vec(&json!({
        "id": "groq-main",
        "display_name": "Groq Production",
        "kind": "groq",
        "base_url": "https://api.groq.com/openai/v1",
        "api_key_env": "GROQ_API_KEY",
        "default_model": "llama-3.3-70b-versatile"
    }))
    .unwrap();
    let resp = route_with_custom_providers(
        &http_req(
            "POST",
            CUSTOM_PROVIDERS_PATH,
            Some(&update_payload),
            Some(TEST_TOKEN),
        ),
        &snap,
        Some(&store),
        None,
        Some(&secrets),
        Some(&tok),
        fixed_now(),
    );
    assert_eq!(resp.status, 200);
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(body["created"], false);
    assert_eq!(body["provider"]["display_name"], "Groq Production");

    let reloaded = CustomProviderStore::new(&dir);
    let listed = reloaded.list().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].display_name, "Groq Production");

    // 4. DELETE removes the provider (200), second DELETE returns 404.
    let resp = route_with_custom_providers(
        &http_req(
            "DELETE",
            "/v1/providers/custom/groq-main",
            None,
            Some(TEST_TOKEN),
        ),
        &snap,
        Some(&store),
        None,
        Some(&secrets),
        Some(&tok),
        fixed_now(),
    );
    assert_eq!(resp.status, 200);
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(body["deleted"], true);
    assert_eq!(body["id"], "groq-main");

    let resp = route_with_custom_providers(
        &http_req(
            "DELETE",
            "/v1/providers/custom/groq-main",
            None,
            Some(TEST_TOKEN),
        ),
        &snap,
        Some(&store),
        None,
        Some(&secrets),
        Some(&tok),
        fixed_now(),
    );
    assert_eq!(resp.status, 404);
    assert!(reloaded.list().unwrap().is_empty());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn raw_api_keys_are_rejected_and_never_persisted() {
    let dir = temp_root("fw-custom-providers-secrets");
    let store = CustomProviderStore::new(&dir);
    let raw_secret = concat!("sk-proj-", "neverpersist", "thissecret1234567890");
    let secrets: Arc<dyn SecretLookup> =
        Arc::new(MapSecretLookup::default().with("OPENROUTER_API_KEY", raw_secret));
    let status = json!({});
    let providers = json!({});
    let snap = Snapshot {
        status: &status,
        providers: &providers,
    };
    let tok = bearer();

    // Reject forbidden raw secret field names.
    for bad_payload in [
        json!({
            "id": "bad1",
            "display_name": "Bad",
            "kind": "openrouter",
            "base_url": "https://openrouter.ai/api/v1",
            "api_key": raw_secret
        }),
        json!({
            "id": "bad2",
            "display_name": "Bad",
            "kind": "openrouter",
            "base_url": "https://openrouter.ai/api/v1",
            "api_key_env": raw_secret
        }),
        json!({
            "id": "bad3",
            "display_name": "Bad",
            "kind": "openrouter",
            "base_url": "https://openrouter.ai/api/v1",
            "api_key_env": "OPENROUTER_API_KEY=sk-1234567890abcdef"
        }),
        json!({
            "id": "bad4",
            "display_name": format!("My key {raw_secret}"),
            "kind": "openrouter",
            "base_url": "https://openrouter.ai/api/v1"
        }),
        json!({
            "id": "bad5",
            "display_name": "Bad",
            "kind": "openrouter",
            "base_url": "https://openrouter.ai/api/v1",
            "token": "abc"
        }),
    ] {
        let bytes = serde_json::to_vec(&bad_payload).unwrap();
        let resp = route_with_custom_providers(
            &http_req(
                "POST",
                CUSTOM_PROVIDERS_PATH,
                Some(&bytes),
                Some(TEST_TOKEN),
            ),
            &snap,
            Some(&store),
            None,
            Some(&secrets),
            Some(&tok),
            fixed_now(),
        );
        assert_eq!(
            resp.status, 400,
            "payload should be rejected: {bad_payload}"
        );
    }
    assert!(!store.path().exists());

    // Persist valid env-var reference and verify disk file + response contain zero raw secret.
    let valid = serde_json::to_vec(&json!({
        "id": "openrouter-main",
        "display_name": "OpenRouter",
        "kind": "openrouter",
        "base_url": "https://openrouter.ai/api/v1",
        "api_key_env": "OPENROUTER_API_KEY"
    }))
    .unwrap();
    let resp = route_with_custom_providers(
        &http_req(
            "POST",
            CUSTOM_PROVIDERS_PATH,
            Some(&valid),
            Some(TEST_TOKEN),
        ),
        &snap,
        Some(&store),
        None,
        Some(&secrets),
        Some(&tok),
        fixed_now(),
    );
    assert_eq!(resp.status, 201);
    let resp_text = std::str::from_utf8(&resp.body).unwrap();
    assert!(!resp_text.contains(raw_secret));
    assert!(resp_text.contains("OPENROUTER_API_KEY"));
    assert!(resp_text.contains("\"redacted\""));

    let on_disk = fs::read_to_string(store.path()).unwrap();
    assert!(!on_disk.contains(raw_secret));
    assert!(on_disk.contains("OPENROUTER_API_KEY"));

    // Verify TransportRequest Debug redacts Authorization and x-api-key headers.
    let tr = TransportRequest {
        method: HttpMethod::Get,
        url: "https://openrouter.ai/api/v1/models".into(),
        headers: vec![
            ("Authorization".into(), format!("Bearer {raw_secret}")),
            ("x-api-key".into(), raw_secret.into()),
            ("anthropic-version".into(), ANTHROPIC_API_VERSION.into()),
        ],
        body: Vec::new(),
        timeout: DEFAULT_PROBE_TIMEOUT,
        max_response_bytes: MAX_TRANSPORT_RESPONSE_BYTES,
    };
    let dbg = format!("{tr:?}");
    assert!(!dbg.contains(raw_secret));
    assert!(dbg.contains(REDACTED));
    assert!(dbg.contains(ANTHROPIC_API_VERSION));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn strict_url_scheme_and_host_validation() {
    // Accepted URLs
    assert_eq!(
        validate_provider_base_url(CustomProviderKind::Ollama, "http://127.0.0.1:11434/").unwrap(),
        "http://127.0.0.1:11434"
    );
    assert_eq!(
        validate_provider_base_url(CustomProviderKind::Llamacpp, "http://localhost:8089/v1/")
            .unwrap(),
        "http://localhost:8089/v1"
    );
    assert_eq!(
        validate_provider_base_url(CustomProviderKind::OpenaiCompatible, "http://[::1]:8080")
            .unwrap(),
        "http://[::1]:8080"
    );
    assert_eq!(
        validate_provider_base_url(CustomProviderKind::Deepseek, "https://api.deepseek.com/v1")
            .unwrap(),
        "https://api.deepseek.com/v1"
    );
    assert_eq!(
        validate_provider_base_url(CustomProviderKind::CustomCli, "").unwrap(),
        ""
    );

    // Rejected URLs
    for bad in [
        "ftp://example.com/v1",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "ws://127.0.0.1:8080",
        "api.openai.com/v1",
        "http://api.openai.com/v1",
        concat!("http://", "10.0.0.5:8080/v1"),
        "https://user:pass@api.openai.com/v1",
        "https://api.openai.com/v1?api_key=abc",
        "https://api.openai.com/v1#frag",
        "https://api.openai.com/v1/../admin",
        "https://api.openai.com/v1/%2e%2e/admin",
        concat!("https://", "169.254.169.254/latest"),
        "http://0.0.0.0:8080",
        "https://api.openai.com:0/v1",
        "https://api.openai.com/v1\\evil",
    ] {
        assert!(
            validate_provider_base_url(CustomProviderKind::OpenaiCompatible, bad).is_err(),
            "expected URL rejection for: {bad}"
        );
    }

    // Non-CLI provider requires a non-empty base_url.
    assert!(validate_provider_base_url(CustomProviderKind::Openrouter, "").is_err());
}

#[test]
fn http_routes_enforce_auth_methods_and_fail_closed_corrupt_store() {
    let dir = temp_root("fw-provider-ingest-auth");
    let store = CustomProviderStore::new(&dir);
    let status = json!({});
    let providers = json!({});
    let snap = Snapshot {
        status: &status,
        providers: &providers,
    };
    let tok = bearer();

    // Missing auth -> 401
    let resp = route_with_custom_providers(
        &http_req("GET", CUSTOM_PROVIDERS_PATH, None, None),
        &snap,
        Some(&store),
        None,
        None,
        Some(&tok),
        fixed_now(),
    );
    assert_eq!(resp.status, 401);

    // No configured token -> 401 (fail-closed)
    let resp = route_with_custom_providers(
        &http_req("GET", CUSTOM_PROVIDERS_PATH, None, None),
        &snap,
        Some(&store),
        None,
        None,
        None,
        fixed_now(),
    );
    assert_eq!(resp.status, 401);

    // Wrong method on /v1/providers/ingest -> 405
    let resp = route_with_custom_providers(
        &http_req("GET", PROVIDER_INGEST_PATH, None, Some(TEST_TOKEN)),
        &snap,
        Some(&store),
        None,
        None,
        Some(&tok),
        fixed_now(),
    );
    assert_eq!(resp.status, 405);

    // Wrong method on /v1/providers/custom/:id -> 405
    let resp = route_with_custom_providers(
        &http_req("GET", "/v1/providers/custom/abc", None, Some(TEST_TOKEN)),
        &snap,
        Some(&store),
        None,
        None,
        Some(&tok),
        fixed_now(),
    );
    assert_eq!(resp.status, 405);

    // Corrupt store fails closed with 503 and is never overwritten.
    fs::write(store.path(), b"{corrupt json").unwrap();
    let resp = route_with_custom_providers(
        &http_req("GET", CUSTOM_PROVIDERS_PATH, None, Some(TEST_TOKEN)),
        &snap,
        Some(&store),
        None,
        None,
        Some(&tok),
        fixed_now(),
    );
    assert_eq!(resp.status, 503);
    assert_eq!(fs::read(store.path()).unwrap(), b"{corrupt json");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn custom_providers_on_disk_is_base_bb4a0497_rollback_compatible() {
    use serde::Deserialize;
    // Frozen base `bb4a0497` structs (`#[serde(deny_unknown_fields)]`, no `supports_reasoning_effort`,
    // and validator rejecting empty `effort_levels`).
    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct BaseIngestedModelProfile {
        id: String,
        ttft_ms: Option<f64>,
        tokens_per_sec: Option<f64>,
        #[allow(dead_code)]
        supports_tools: bool,
        #[allow(dead_code)]
        supports_json_mode: bool,
        #[allow(dead_code)]
        supports_vision: bool,
        #[allow(dead_code)]
        supports_thinking: bool,
        context_window: Option<u64>,
        effort_levels: Vec<String>,
        #[allow(dead_code)]
        speed_probed: bool,
        #[serde(default)]
        probe_error: Option<String>,
        ingested_at: String,
    }

    impl BaseIngestedModelProfile {
        fn validate(&self) -> Result<(), &'static str> {
            validate_model_id(&self.id).map_err(|_| "id")?;
            if let Some(v) = self.ttft_ms
                && (!v.is_finite() || v < 0.0)
            {
                return Err("ttft_ms");
            }
            if let Some(v) = self.tokens_per_sec
                && (!v.is_finite() || v < 0.0)
            {
                return Err("tokens_per_sec");
            }
            if self.context_window == Some(0) {
                return Err("context_window");
            }
            if self.effort_levels.is_empty()
                || self.effort_levels.len() > CANONICAL_EFFORT_LEVELS.len()
                || !self
                    .effort_levels
                    .iter()
                    .all(|lvl| CANONICAL_EFFORT_LEVELS.contains(&lvl.as_str()))
            {
                return Err("invalid_effort_levels");
            }
            if let Some(ref err) = self.probe_error
                && err.len() > MAX_PROBE_ERROR_LEN
            {
                return Err("probe_error");
            }
            chrono::DateTime::parse_from_rfc3339(&self.ingested_at).map_err(|_| "ingested_at")?;
            Ok(())
        }
    }

    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct BaseCustomProviderRecord {
        id: String,
        #[allow(dead_code)]
        display_name: String,
        #[allow(dead_code)]
        kind: CustomProviderKind,
        #[allow(dead_code)]
        base_url: String,
        #[serde(default)]
        #[allow(dead_code)]
        api_key_env: Option<String>,
        #[serde(default)]
        #[allow(dead_code)]
        default_model: Option<String>,
        #[serde(default)]
        ingested_models: Vec<BaseIngestedModelProfile>,
        #[allow(dead_code)]
        created_at: String,
        #[allow(dead_code)]
        updated_at: String,
        #[serde(default)]
        #[allow(dead_code)]
        last_ingested_at: Option<String>,
    }

    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct BaseCustomProvidersDocument {
        schema_version: u8,
        providers: Vec<BaseCustomProviderRecord>,
    }

    let dir = temp_root("fw-custom-providers-rollback");
    let store = CustomProviderStore::new(&dir);
    let secrets: Arc<dyn SecretLookup> = Arc::new(MapSecretLookup::default());

    store
        .upsert(
            UpsertCustomProviderRequest {
                id: "anthro-rollback".into(),
                display_name: "Anthropic Rollback".into(),
                kind: CustomProviderKind::AnthropicCompatible,
                base_url: "https://api.anthropic.com".into(),
                api_key_env: None,
                default_model: None,
                ingested_models: None,
            },
            fixed_now(),
        )
        .unwrap();

    let mock = Arc::new(MockTransport::new(|_req| {
        Ok(TransportResponse {
            status: 200,
            body: serde_json::to_vec(&json!({
                "data": [
                    {
                        "id": "claude-opus-5-6",
                        "supported_effort_levels": ["low", "medium", "high", "ultrathink"]
                    },
                    {
                        "id": "claude-sonnet-5-6",
                        "capabilities": { "reasoning_effort": false }
                    }
                ]
            }))
            .unwrap(),
            ttft_ms: 10.0,
            total_ms: 15.0,
        })
    }));

    let report = ingest_provider_models(
        &store,
        ProviderIngestRequest {
            provider_id: "anthro-rollback".into(),
            sample_models: Some(SampleModelsSpec::Limit(4)),
            model_ids: None,
            run_speed_probe: false,
        },
        mock.as_ref(),
        secrets.as_ref(),
        fixed_now(),
    )
    .unwrap();
    assert_eq!(report.ingested_count, 2);

    // 1. Exact on-disk custom-providers.json must deserialize and validate under frozen bb4a0497 structs.
    let disk_bytes = fs::read(store.path()).unwrap();
    let disk_text = std::str::from_utf8(&disk_bytes).unwrap();
    assert!(
        !disk_text.contains("supports_reasoning_effort"),
        "custom-providers.json must not contain unknown field supports_reasoning_effort: {disk_text}"
    );
    let base_doc: BaseCustomProvidersDocument = serde_json::from_slice(&disk_bytes)
        .expect("base bb4a0497 must deserialize custom-providers.json");
    assert_eq!(base_doc.schema_version, CUSTOM_PROVIDERS_SCHEMA_VERSION);
    assert_eq!(base_doc.providers.len(), 1);
    assert_eq!(base_doc.providers[0].id, "anthro-rollback");
    for model in &base_doc.providers[0].ingested_models {
        model
            .validate()
            .expect("base bb4a0497 validator must accept every persisted model profile");
        assert!(
            !model.effort_levels.is_empty(),
            "base bb4a0497 rejects empty effort_levels on disk"
        );
    }

    // 2. Sidecar exists and fresh CustomProviderStore restores supports_reasoning_effort: false and effort_levels: [].
    assert!(store.extensions_path().is_file());
    let reloaded = CustomProviderStore::new(&dir)
        .get("anthro-rollback")
        .unwrap()
        .unwrap();
    let opus = reloaded
        .ingested_models
        .iter()
        .find(|m| m.id == "claude-opus-5-6")
        .unwrap();
    assert_eq!(opus.supports_reasoning_effort, Some(true));
    assert_eq!(
        opus.effort_levels,
        vec!["low", "medium", "high", "ultrathink"]
    );
    let sonnet = reloaded
        .ingested_models
        .iter()
        .find(|m| m.id == "claude-sonnet-5-6")
        .unwrap();
    assert_eq!(sonnet.supports_reasoning_effort, Some(false));
    assert!(sonnet.effort_levels.is_empty());

    let prior = fs::read(store.extensions_path()).unwrap();
    for missing in ["ingested_at", "record_sha256"] {
        let mut unbound: Value = serde_json::from_slice(&prior).unwrap();
        for entry in unbound["models"].as_array_mut().unwrap() {
            entry.as_object_mut().unwrap().remove(missing);
        }
        fs::write(store.extensions_path(), serde_json::to_vec(&unbound).unwrap()).unwrap();
        assert!(store.list().unwrap()[0].ingested_models.iter().all(|m| m.supports_reasoning_effort.is_none()));
    }
    fs::write(store.extensions_path(), &prior).unwrap();
    for delete in [false, true] {
        let mut profiles = reloaded.ingested_models.clone();
        if delete {
            profiles.retain(|m| m.id != sonnet.id);
        } else {
            let model = profiles.iter_mut().find(|m| m.id == sonnet.id).unwrap();
            model.supports_reasoning_effort = Some(true);
            model.effort_levels = vec!["high".into()];
        }
        store.record_ingested_models("anthro-rollback", profiles, fixed_now()).unwrap();
        let committed = store.list().unwrap();
        let union = crate::storage::model_sidecar::stage(
            &prior, &fs::read(store.path()).unwrap(), &fs::read(store.extensions_path()).unwrap(),
        ).unwrap();
        fs::write(store.extensions_path(), union).unwrap();
        assert_eq!(store.list().unwrap(), committed);
        fs::write(store.path(), &disk_bytes).unwrap();
        assert_eq!(CustomProviderStore::new(&dir).list().unwrap()[0], reloaded);
        fs::write(store.extensions_path(), &prior).unwrap();
    }

    // 3. Simulate a rolled-back bb4a0497 binary re-ingesting claude-sonnet-5-6 at a newer timestamp:
    // rolling forward must not apply the stale disabled sidecar entry over the newer ingestion.
    let mut disk_json: Value = serde_json::from_slice(&disk_bytes).unwrap();
    for model in disk_json["providers"][0]["ingested_models"]
        .as_array_mut()
        .unwrap()
    {
        if model["id"] == "claude-sonnet-5-6" {
            model["effort_levels"] = json!(["low", "medium", "high"]);
            model["ingested_at"] = json!("2026-12-08T00:00:00+00:00");
        }
    }
    fs::write(store.path(), serde_json::to_vec_pretty(&disk_json).unwrap()).unwrap();
    let after_rollback = CustomProviderStore::new(&dir)
        .get("anthro-rollback")
        .unwrap()
        .unwrap();
    let sonnet_after = after_rollback
        .ingested_models
        .iter()
        .find(|m| m.id == "claude-sonnet-5-6")
        .unwrap();
    assert_eq!(sonnet_after.supports_reasoning_effort, None);
    assert_eq!(sonnet_after.effort_levels, vec!["low", "medium", "high"]);

    // A new sidecar alone cannot change a previous generation.
    let primary = fs::read(store.path()).unwrap();
    let mut profiles = after_rollback.ingested_models.clone();
    let next = profiles.iter_mut().find(|m| m.id == "claude-sonnet-5-6").unwrap();
    next.ingested_at = "2026-12-09T00:00:00Z".into();
    next.supports_reasoning_effort = Some(false);
    next.effort_levels.clear();
    store.record_ingested_models("anthro-rollback", profiles.clone(), fixed_now()).unwrap();
    fs::write(store.path(), &primary).unwrap();
    assert_eq!(store.get("anthro-rollback").unwrap().unwrap(), after_rollback);

    let empty = json!({});
    let snap = Snapshot { status: &empty, providers: &empty };
    for mut model in [opus.clone(), sonnet_after.clone()] {
        model.id = "duplicate".into();
        let payload = serde_json::to_vec(&json!({
            "id":"groq-main", "display_name":"Groq", "kind":"groq",
            "base_url":"https://api.groq.com/openai/v1/",
            "ingested_models":[model,model]
        })).unwrap();
        let res = route_with_custom_providers(
            &http_req("POST", CUSTOM_PROVIDERS_PATH, Some(&payload), Some(TEST_TOKEN)),
            &snap, Some(&store), None, None, Some(&bearer()), fixed_now(),
        );
        assert_eq!(res.status, 400, "{}", String::from_utf8_lossy(&res.body));
        assert!(String::from_utf8_lossy(&res.body).contains("duplicate_model_id"));
    }

    fs::remove_file(store.extensions_path()).unwrap();
    fs::create_dir(store.extensions_path()).unwrap();
    assert!(store.record_ingested_models("anthro-rollback", profiles, fixed_now()).is_err());
    assert_eq!(fs::read(store.path()).unwrap(), primary);

    let _ = fs::remove_dir_all(&dir);
}
