use super::*;
use fw_core::secrets::REDACTED;

#[test]
fn crud_persistence_and_atomic_reload() {
    let dir = temp_root("fw-custom-providers-crud");
    let store = CustomProviderStore::new(&dir);
    let secrets: Arc<dyn SecretLookup> = Arc::new(
        MapSecretLookup::default().with(
            "ORBIS_CUSTOM_PROVIDER_KEY_GROQ",
            "gsk_supersecretvalue1234567890",
        ),
    );
    let status = json!({});
    let providers = json!({});
    let snap = Snapshot {
        status: &status.into(),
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
        "api_key_env": "ORBIS_CUSTOM_PROVIDER_KEY_GROQ",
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
    assert_eq!(
        body["provider"]["api_key_env"],
        "ORBIS_CUSTOM_PROVIDER_KEY_GROQ"
    );
    assert_eq!(body["provider"]["api_key_present"], true);
    assert_eq!(body["provider"]["api_key_status"], "redacted");

    // 3. Upsert updates existing provider (200) and persists across fresh store instance.
    let update_payload = serde_json::to_vec(&json!({
        "id": "groq-main",
        "display_name": "Groq Production",
        "kind": "groq",
        "base_url": "https://api.groq.com/openai/v1",
        "api_key_env": "ORBIS_CUSTOM_PROVIDER_KEY_GROQ",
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
    let secrets: Arc<dyn SecretLookup> = Arc::new(
        MapSecretLookup::default().with("ORBIS_CUSTOM_PROVIDER_KEY_OPENROUTER", raw_secret),
    );
    let status = json!({});
    let providers = json!({});
    let snap = Snapshot {
        status: &status.into(),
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
        "api_key_env": "ORBIS_CUSTOM_PROVIDER_KEY_OPENROUTER"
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
    assert!(resp_text.contains("ORBIS_CUSTOM_PROVIDER_KEY_OPENROUTER"));
    assert!(resp_text.contains("\"redacted\""));

    let on_disk = fs::read_to_string(store.path()).unwrap();
    assert!(!on_disk.contains(raw_secret));
    assert!(on_disk.contains("ORBIS_CUSTOM_PROVIDER_KEY_OPENROUTER"));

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
        status: &status.into(),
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
fn api_key_env_requires_dedicated_prefix_and_blocks_ambient_secret_probing() {
    for valid in [
        "ORBIS_CUSTOM_PROVIDER_KEY_GROQ",
        "ORBIS_CUSTOM_PROVIDER_KEY_OPENROUTER_2",
        "FW_CUSTOM_KEY_LOCAL",
        "FW_CUSTOM_KEY_1",
    ] {
        assert_eq!(validate_api_key_env(valid), Ok(()), "expected valid: {valid}");
        assert_eq!(
            EnvSecretLookup.lookup_with(valid, |_| Some("synthetic-custom-value".into())),
            Some("synthetic-custom-value".into()),
            "expected lookup success for {valid}"
        );
    }

    for rejected in [
        "GITHUB_TOKEN",
        "ANTHROPIC_API_KEY",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "OPENAI_API_KEY",
        "GEMINI_API_KEY",
        "GROQ_API_KEY",
        "OPENROUTER_API_KEY",
        "PATH",
        "CARGO_PKG_NAME",
        "ORBIS_CUSTOM_PROVIDER_KEY_",
        "ORBIS_CUSTOM_PROVIDER_KEY___",
        "FW_CUSTOM_KEY_",
        "FW_CUSTOM_KEY___",
        "fw_custom_key_lower",
    ] {
        assert_eq!(
            validate_api_key_env(rejected),
            Err(ProviderIngestError::InvalidInput("invalid_api_key_env")),
            "expected rejection for {rejected}"
        );
        assert_eq!(
            EnvSecretLookup.lookup_with(rejected, |_| Some("ambient-secret".into())),
            None,
            "EnvSecretLookup must never resolve {rejected}"
        );
    }

    // Real process env vars (guaranteed set under cargo test) must never be readable.
    for ambient in ["PATH", "CARGO", "CARGO_PKG_NAME"] {
        assert_eq!(
            EnvSecretLookup.lookup(ambient),
            None,
            "ambient process env var {ambient} must not be readable"
        );
    }

    // HTTP POST /v1/providers/custom rejects non-prefixed env var names before storing or probing.
    let dir = temp_root("fw-custom-providers-prefix-guard");
    let store = CustomProviderStore::new(&dir);
    let secrets: Arc<dyn SecretLookup> = Arc::new(
        MapSecretLookup::default()
            .with("GITHUB_TOKEN", "synthetic-gh-token")
            .with("ANTHROPIC_API_KEY", "synthetic-ant-token")
            .with("CLAUDE_CODE_OAUTH_TOKEN", "synthetic-oauth-token")
            .with("OPENAI_API_KEY", "synthetic-oai-token")
            .with("GEMINI_API_KEY", "synthetic-gem-token"),
    );
    let status = json!({});
    let providers = json!({});
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let tok = bearer();
    for forbidden_env in [
        "GITHUB_TOKEN",
        "ANTHROPIC_API_KEY",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "OPENAI_API_KEY",
        "GEMINI_API_KEY",
    ] {
        let payload = serde_json::to_vec(&json!({
            "id": "probe-attempt",
            "display_name": "Probe",
            "kind": "openai_compatible",
            "base_url": "http://127.0.0.1:9999/v1",
            "api_key_env": forbidden_env
        }))
        .unwrap();
        let resp = route_with_custom_providers(
            &http_req("POST", CUSTOM_PROVIDERS_PATH, Some(&payload), Some(TEST_TOKEN)),
            &snap,
            Some(&store),
            None,
            Some(&secrets),
            Some(&tok),
            fixed_now(),
        );
        assert_eq!(resp.status, 400, "must reject {forbidden_env}");
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(body["error"]["code"], "invalid_api_key_env");
    }

    // Even a manually constructed record with a non-prefixed env var never probes secrets in to_view.
    let crafted = CustomProviderRecord {
        id: "crafted".into(),
        display_name: "Crafted".into(),
        kind: CustomProviderKind::OpenaiCompatible,
        base_url: "http://127.0.0.1:9999".into(),
        api_key_env: Some("GITHUB_TOKEN".into()),
        default_model: None,
        ingested_models: Vec::new(),
        created_at: fixed_now().to_rfc3339(),
        updated_at: fixed_now().to_rfc3339(),
        last_ingested_at: None,
    };
    let view = crafted.to_view(secrets.as_ref());
    assert!(!view.api_key_present);
    assert_eq!(view.api_key_status, ApiKeyStatus::Missing);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn legacy_store_entry_remains_manageable_while_blocking_ambient_secret_lookup() {
    let dir = temp_root("fw-custom-providers-legacy-store");
    let store = CustomProviderStore::new(&dir);
    let legacy_doc = json!({
        "schema_version": 1,
        "providers": [
            {
                "id": "groq-legacy",
                "display_name": "Legacy Groq",
                "kind": "groq",
                "base_url": "https://api.groq.com/openai/v1",
                "api_key_env": "GROQ_API_KEY",
                "default_model": "llama-3.3-70b-versatile",
                "ingested_models": [],
                "created_at": fixed_now().to_rfc3339(),
                "updated_at": fixed_now().to_rfc3339(),
                "last_ingested_at": null
            },
            {
                "id": "groq-legacy-delete",
                "display_name": "Legacy Delete",
                "kind": "groq",
                "base_url": "https://api.groq.com/openai/v1",
                "api_key_env": "GROQ_API_KEY",
                "default_model": null,
                "ingested_models": [],
                "created_at": fixed_now().to_rfc3339(),
                "updated_at": fixed_now().to_rfc3339(),
                "last_ingested_at": null
            }
        ]
    });
    fs::write(store.path(), serde_json::to_vec_pretty(&legacy_doc).unwrap()).unwrap();

    let ambient_secret = "gsk_ambient_secret_must_never_be_read";
    let prefixed_secret = "gsk_prefixed_secret_value";
    let secrets: Arc<dyn SecretLookup> = Arc::new(
        MapSecretLookup::default()
            .with("GROQ_API_KEY", ambient_secret)
            .with("ORBIS_CUSTOM_PROVIDER_KEY_GROQ", prefixed_secret),
    );
    let status = json!({});
    let providers = json!({});
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let tok = bearer();

    // EnvSecretLookup still refuses to read legacy unprefixed env vars.
    assert_eq!(
        EnvSecretLookup.lookup_with("GROQ_API_KEY", |_| Some(ambient_secret.into())),
        None
    );

    // Store list succeeds (no 503) and to_view reports missing without probing GROQ_API_KEY.
    let records = store.list().unwrap();
    assert_eq!(records.len(), 2);
    let direct_view = records[0].to_view(secrets.as_ref());
    assert!(!direct_view.api_key_present);
    assert_eq!(direct_view.api_key_status, ApiKeyStatus::Missing);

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
    let body_text = std::str::from_utf8(&resp.body).unwrap();
    assert!(!body_text.contains(ambient_secret));
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(body["count"], 2);
    assert_eq!(body["providers"][0]["id"], "groq-legacy");
    assert_eq!(body["providers"][0]["api_key_env"], "GROQ_API_KEY");
    assert_eq!(body["providers"][0]["api_key_present"], false);
    assert_eq!(body["providers"][0]["api_key_status"], "missing");

    // Re-upserting with legacy GROQ_API_KEY is still rejected with 400.
    let bad_update = serde_json::to_vec(&json!({
        "id": "groq-legacy",
        "display_name": "Legacy Groq",
        "kind": "groq",
        "base_url": "https://api.groq.com/openai/v1",
        "api_key_env": "GROQ_API_KEY"
    }))
    .unwrap();
    let resp = route_with_custom_providers(
        &http_req(
            "POST",
            CUSTOM_PROVIDERS_PATH,
            Some(&bad_update),
            Some(TEST_TOKEN),
        ),
        &snap,
        Some(&store),
        None,
        Some(&secrets),
        Some(&tok),
        fixed_now(),
    );
    assert_eq!(resp.status, 400);
    let err_body: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(err_body["error"]["code"], "invalid_api_key_env");

    // Upserting to a dedicated prefix succeeds even while another legacy entry remains.
    let migrated = serde_json::to_vec(&json!({
        "id": "groq-legacy",
        "display_name": "Migrated Groq",
        "kind": "groq",
        "base_url": "https://api.groq.com/openai/v1",
        "api_key_env": "ORBIS_CUSTOM_PROVIDER_KEY_GROQ"
    }))
    .unwrap();
    let resp = route_with_custom_providers(
        &http_req(
            "POST",
            CUSTOM_PROVIDERS_PATH,
            Some(&migrated),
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
    assert_eq!(body["provider"]["api_key_present"], true);
    assert_eq!(body["provider"]["api_key_status"], "redacted");

    // Deleting an untouched legacy entry works cleanly.
    let resp = route_with_custom_providers(
        &http_req(
            "DELETE",
            "/v1/providers/custom/groq-legacy-delete",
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
    assert_eq!(store.list().unwrap().len(), 1);

    let _ = fs::remove_dir_all(&dir);
}
