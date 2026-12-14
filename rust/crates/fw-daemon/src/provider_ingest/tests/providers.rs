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
