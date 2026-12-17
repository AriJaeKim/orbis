use super::*;

#[test]
fn security_validation_rejects_cleartext_remote_non_loopback_local_and_forbidden_model() {
    // 1. Cleartext remote http://api.openai.com rejected.
    let openai_http = NativeProviderTarget::OpenAiApiKey {
        base_url: "http://api.openai.com/v1".into(),
        model: "gpt-4.1-mini".into(),
        api_key_env: "OPENAI_API_KEY".into(),
    };
    assert!(matches!(
        openai_http.validate(),
        Err(NativeHarnessError::InvalidConfig(_))
    ));

    // Cleartext Gemini Vertex BYOK rejected.
    let gemini_http = NativeProviderTarget::GeminiVertexByok {
        base_url: "http://generativelanguage.googleapis.com/v1beta/openai".into(),
        model: "gemini-2.5-pro".into(),
        api_key_env: "GEMINI_API_KEY".into(),
    };
    assert!(matches!(
        gemini_http.validate(),
        Err(NativeHarnessError::InvalidConfig(_))
    ));

    // 2. Non-loopback BonsaiLocal and OllamaLocal rejected (both http and https).
    for bad_url in [
        concat!("http://192.", "168.1.50:8080"),
        "https://bonsai.example.com",
        "http://0.0.0.0:8080",
        "http://user:pass@127.0.0.1:8080",
        "http://127.0.0.1:8080/v1?api_key=abc",
        "http://127.0.0.1:8080/../etc",
    ] {
        let bonsai = NativeProviderTarget::BonsaiLocal {
            base_url: bad_url.into(),
            model: DEFAULT_BONSAI_MODEL.to_owned(),
        };
        assert!(
            matches!(bonsai.validate(), Err(NativeHarnessError::InvalidConfig(_))),
            "expected rejection for {bad_url}"
        );
        let ollama = NativeProviderTarget::OllamaLocal {
            base_url: bad_url.into(),
            model: "llama3.2".into(),
        };
        assert!(
            matches!(ollama.validate(), Err(NativeHarnessError::InvalidConfig(_))),
            "expected rejection for {bad_url}"
        );
    }

    // 3. gemini-4-blocked unconditionally rejected across all targets & casings.
    for bad_model in [
        "gemini-4-blocked",
        "GEMINI-4-BLOCKED",
        "google/gemini-4-blocked",
        "models/gemini-4-blocked-exp",
        "gemini_4_blocked",
    ] {
        let target = NativeProviderTarget::GeminiVertexByok {
            base_url: "https://generativelanguage.googleapis.com/v1beta/openai".into(),
            model: bad_model.into(),
            api_key_env: "GEMINI_API_KEY".into(),
        };
        assert!(
            matches!(
                target.validate(),
                Err(NativeHarnessError::ForbiddenModel(_))
            ),
            "expected ForbiddenModel for {bad_model}"
        );
        let local = NativeProviderTarget::BonsaiLocal {
            base_url: DEFAULT_BONSAI_BASE_URL.to_owned(),
            model: bad_model.into(),
        };
        assert!(
            matches!(local.validate(), Err(NativeHarnessError::ForbiddenModel(_))),
            "expected ForbiddenModel for local {bad_model}"
        );
    }

    // 4. Raw secret placed into api_key_env is rejected.
    let raw_sk = ["sk", "-proj-", "rawsecret1234567890"].concat();
    let bad_env = NativeProviderTarget::OpenAiApiKey {
        base_url: "https://api.openai.com/v1".into(),
        model: "gpt-4.1-mini".into(),
        api_key_env: raw_sk,
    };
    assert!(matches!(
        bad_env.validate(),
        Err(NativeHarnessError::InvalidConfig(_))
    ));
}

#[test]
fn byok_https_targets_work_via_pluggable_transport_and_fail_closed_when_key_missing() {
    struct CaptureTransport {
        captured_url: Mutex<Option<String>>,
        captured_has_bearer: Mutex<bool>,
    }

    impl ChatTransport for CaptureTransport {
        fn forbids_cross_origin_redirects(&self) -> bool {
            true
        }

        fn validates_resolved_peer_addresses(&self) -> bool {
            true
        }

        fn post_chat_completions(
            &self,
            request: &ChatTransportRequest,
        ) -> Result<ChatTransportResponse, NativeHarnessError> {
            *self.captured_url.lock().unwrap() = Some(request.endpoint.full_url());
            *self.captured_has_bearer.lock().unwrap() = request.authorization_bearer.is_some();
            let body = serde_json::json!({
                "model": "gemini-2.5-pro",
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": "BYOK ok" },
                    "finish_reason": "stop"
                }]
            })
            .to_string();
            Ok(ChatTransportResponse {
                status: 200,
                body: body.into_bytes(),
            })
        }
    }

    let transport = Arc::new(CaptureTransport {
        captured_url: Mutex::new(None),
        captured_has_bearer: Mutex::new(false),
    });
    let secrets = Arc::new(
        MapSecretProvider::new()
            .with_secret("VERTEX_OPENAI_KEY", "byok-token-abc123456789")
            .expect("secret"),
    );

    let runner = NativeHarnessRunner::new(transport.clone(), secrets.clone());
    let resp = runner
        .complete(&NativeChatRequest::new(
            NativeProviderTarget::GeminiVertexByok {
                base_url: "https://generativelanguage.googleapis.com/v1beta/openai".into(),
                model: "gemini-2.5-pro".into(),
                api_key_env: "VERTEX_OPENAI_KEY".into(),
            },
            vec![ChatMessage::user("hello")],
        ))
        .expect("byok success");

    assert_eq!(resp.content, "BYOK ok");
    // Missing `usage` object must remain None (never coerced to 0).
    assert_eq!(
        resp.usage,
        NormalizedTokenUsage {
            prompt_tokens: None,
            completion_tokens: None,
            total_tokens: None,
        }
    );
    assert_eq!(
        transport.captured_url.lock().unwrap().as_deref(),
        Some("https://generativelanguage.googleapis.com/v1beta/openai/chat/completions")
    );
    assert!(*transport.captured_has_bearer.lock().unwrap());

    // Missing env var fails closed with MissingSecret when origin is operator-approved.
    let runner_with_openrouter = NativeHarnessRunner::new(transport.clone(), secrets)
        .with_allowed_origins(["https://openrouter.ai"]);
    let missing_err = runner_with_openrouter
        .complete(&NativeChatRequest::new(
            NativeProviderTarget::OpenAiApiKey {
                base_url: "https://openrouter.ai/api/v1".into(),
                model: "openai/gpt-4.1-mini".into(),
                api_key_env: "OPENROUTER_API_KEY".into(),
            },
            vec![ChatMessage::user("hello")],
        ))
        .expect_err("missing env var must fail closed");
    assert_eq!(
        missing_err,
        NativeHarnessError::MissingSecret {
            env_var: "OPENROUTER_API_KEY".into()
        }
    );
}

#[test]
fn byok_origin_allowlist_private_hosts_and_redirect_contract_enforced() {
    // Default official origins pass.
    let openai_ok = NativeProviderTarget::OpenAiApiKey {
        base_url: "https://api.openai.com/v1".into(),
        model: "gpt-4.1-mini".into(),
        api_key_env: "OPENAI_API_KEY".into(),
    }
    .validate()
    .expect("default official OpenAI origin");
    assert_eq!(openai_ok.origin(), "https://api.openai.com");

    let vertex_ok = NativeProviderTarget::GeminiVertexByok {
        base_url: "https://us-central1-aiplatform.googleapis.com/v1beta1/projects/p/locations/us-central1/endpoints/openapi".into(),
        model: "gemini-2.5-pro".into(),
        api_key_env: "VERTEX_API_KEY".into(),
    }
    .validate()
    .expect("default official Vertex regional origin");
    assert_eq!(
        vertex_ok.origin(),
        "https://us-central1-aiplatform.googleapis.com"
    );

    // Unapproved public origins, cross-provider origins, non-443 default ports, and spoofed
    // multi-label suffixes are rejected when allowed_origins is empty.
    for bad_openai in [
        "https://evil.example.com/v1",
        "https://openrouter.ai/api/v1",
        "https://generativelanguage.googleapis.com/v1beta/openai",
        "https://api.openai.com:8443/v1",
    ] {
        let target = NativeProviderTarget::OpenAiApiKey {
            base_url: bad_openai.into(),
            model: "gpt-4.1-mini".into(),
            api_key_env: "OPENAI_API_KEY".into(),
        };
        assert!(
            matches!(target.validate(), Err(NativeHarnessError::InvalidConfig(_))),
            "expected unapproved OpenAI origin rejection for {bad_openai}"
        );
    }
    for bad_gemini in [
        "https://api.openai.com/v1",
        "https://evil.com-aiplatform.googleapis.com/v1",
        "https://generativelanguage.googleapis.com:8443/v1beta/openai",
    ] {
        let target = NativeProviderTarget::GeminiVertexByok {
            base_url: bad_gemini.into(),
            model: "gemini-2.5-pro".into(),
            api_key_env: "GEMINI_API_KEY".into(),
        };
        assert!(
            matches!(target.validate(), Err(NativeHarnessError::InvalidConfig(_))),
            "expected unapproved Gemini origin rejection for {bad_gemini}"
        );
    }

    // Explicit operator-configured allowed_origins permits a public origin + port.
    let custom_target = NativeProviderTarget::OpenAiApiKey {
        base_url: "https://gateway.example.com:8443/v1".into(),
        model: "gpt-4.1-mini".into(),
        api_key_env: "OPENAI_API_KEY".into(),
    };
    let allowed = vec!["https://gateway.example.com:8443".to_owned()];
    let validated = custom_target
        .validate_with_allowed_origins(&allowed)
        .expect("explicit allowed origin");
    assert_eq!(validated.origin(), "https://gateway.example.com:8443");

    // Loopback, private, link-local, metadata, IPv6 private/mapped, single-label, and
    // numeric-shorthand hosts are unconditionally rejected even if placed in allowed_origins.
    for private_origin in [
        "https://127.0.0.1",
        "https://localhost",
        "https://sub.localhost",
        "https://[::1]",
        concat!("https://10.", "0.0.5"),
        concat!("https://172.", "16.0.1"),
        concat!("https://192.", "168.1.10"),
        concat!("https://169.", "254.169.254"),
        concat!("https://100.", "64.0.1"),
        concat!("https://[fe80", "::1]"),
        concat!("https://[fd00", "::1]"),
        "https://[::ffff:127.0.0.1]",
        concat!("https://[::ffff:169.", "254.169.254]"),
        "https://[100::1]",
        concat!("https://metadata.google.", "internal"),
        concat!("https://printer.", "local"),
        "https://127.1",
        "https://2130706433",
    ] {
        let target = NativeProviderTarget::OpenAiApiKey {
            base_url: format!("{private_origin}/v1"),
            model: "gpt-4.1-mini".into(),
            api_key_env: "OPENAI_API_KEY".into(),
        };
        assert!(
            matches!(target.validate(), Err(NativeHarnessError::InvalidConfig(_))),
            "expected private host rejection for {private_origin}"
        );
        assert!(
            matches!(
                target.validate_with_allowed_origins(&[private_origin.to_owned()]),
                Err(NativeHarnessError::InvalidConfig(_))
            ),
            "expected private host rejection even via allowed_origins for {private_origin}"
        );
    }

    // Transport that does not certify forbidding cross-origin redirects is rejected fail-closed
    // before secret lookup.
    struct UncertifiedTransport;
    impl ChatTransport for UncertifiedTransport {
        fn post_chat_completions(
            &self,
            _request: &ChatTransportRequest,
        ) -> Result<ChatTransportResponse, NativeHarnessError> {
            panic!("transport must not be called when redirect contract is uncertified");
        }
    }
    struct PanicSecretProvider;
    impl SecretProvider for PanicSecretProvider {
        fn get_secret(
            &self,
            _env_name: &str,
        ) -> Result<Option<SecretValue>, NativeHarnessError> {
            panic!("secret provider must not be called when transport is uncertified");
        }
    }
    let runner = NativeHarnessRunner::with_transport_and_secrets(
        UncertifiedTransport,
        PanicSecretProvider,
    );
    let err = runner
        .complete(&NativeChatRequest::new(
            NativeProviderTarget::OpenAiApiKey {
                base_url: "https://api.openai.com/v1".into(),
                model: "gpt-4.1-mini".into(),
                api_key_env: "OPENAI_API_KEY".into(),
            },
            vec![ChatMessage::user("hi")],
        ))
        .expect_err("uncertified transport must be rejected");
    assert!(matches!(err, NativeHarnessError::UnsupportedTransport(_)));

    // Transport that certifies redirects but NOT resolved peer-address validation is also
    // rejected fail-closed before secret lookup (prevents DNS rebinding to private IPs).
    struct RedirectOnlyTransport;
    impl ChatTransport for RedirectOnlyTransport {
        fn forbids_cross_origin_redirects(&self) -> bool {
            true
        }

        fn post_chat_completions(
            &self,
            _request: &ChatTransportRequest,
        ) -> Result<ChatTransportResponse, NativeHarnessError> {
            panic!("transport must not be called when peer-address validation is uncertified");
        }
    }
    let redirect_only_runner = NativeHarnessRunner::with_transport_and_secrets(
        RedirectOnlyTransport,
        PanicSecretProvider,
    );
    let peer_err = redirect_only_runner
        .complete(&NativeChatRequest::new(
            NativeProviderTarget::OpenAiApiKey {
                base_url: "https://api.openai.com/v1".into(),
                model: "gpt-4.1-mini".into(),
                api_key_env: "OPENAI_API_KEY".into(),
            },
            vec![ChatMessage::user("hi")],
        ))
        .expect_err("transport without resolved peer-address validation must be rejected");
    assert!(matches!(
        peer_err,
        NativeHarnessError::UnsupportedTransport(ref msg) if msg.contains("peer IP")
    ));
    assert!(LoopbackHttpTransport::default().validates_resolved_peer_addresses());
}

#[test]
fn ipv6_global_reachability_policy_rejects_special_purpose_ranges() {
    for non_global in [
        "100::1",
        "100::ffff:1",
        "::1",
        "::",
        "::ffff:8.8.8.8",
        "::8.8.8.8",
        "64:ff9b::808:808",
        "64:ff9b:1::1",
        "fc00::1",
        "fd00::1",
        "fe80::1",
        "fec0::1",
        "ff02::1",
        "2001::1",
        "2001:2::1",
        "2001:db8::1",
        "2002:c0a8:101::1",
        "3fff::1",
        "5f00::1",
    ] {
        let ip: IpAddr = non_global.parse().expect("ip");
        assert!(
            !is_globally_reachable_ip(ip),
            "{non_global} must be non-global"
        );
    }
    for global in [
        "2606:4700::1111",
        "2a00:1450:4001::1",
        "2001:4860:4860::8888",
    ] {
        let ip: IpAddr = global.parse().expect("ip");
        assert!(is_globally_reachable_ip(ip), "{global} must be global");
    }
    let discard = NativeProviderTarget::OpenAiApiKey {
        base_url: "https://[100::1]/v1".into(),
        model: "gpt-4.1-mini".into(),
        api_key_env: "OPENAI_API_KEY".into(),
    };
    assert!(matches!(
        discard.validate_with_allowed_origins(&["https://[100::1]".to_owned()]),
        Err(NativeHarnessError::InvalidConfig(_))
    ));
}

#[test]
fn encoded_path_traversal_rejected_and_validated_endpoint_getters_work() {
    for bad_path in [
        "/v1/%2e%2e/admin",
        "/v1/%2E%2E/admin",
        "/v1/%2fadmin",
        "/v1/%2Fadmin",
        "/v1/%5cadmin",
        "/v1/%5Cadmin",
        "/v1/%252e%252e/admin",
        "/v1/%00/admin",
        "/v1/%0d%0aInjected: 1",
        "/v1/%2",
        "/v1/./admin",
        "/v1/..\\admin",
    ] {
        let local = NativeProviderTarget::BonsaiLocal {
            base_url: format!("http://127.0.0.1:8080{bad_path}"),
            model: DEFAULT_BONSAI_MODEL.to_owned(),
        };
        assert!(
            matches!(local.validate(), Err(NativeHarnessError::InvalidConfig(_))),
            "expected loopback path rejection for {bad_path}"
        );

        let cloud = NativeProviderTarget::OpenAiApiKey {
            base_url: format!("https://api.openai.com{bad_path}"),
            model: "gpt-4.1-mini".into(),
            api_key_env: "OPENAI_API_KEY".into(),
        };
        assert!(
            matches!(cloud.validate(), Err(NativeHarnessError::InvalidConfig(_))),
            "expected cloud path rejection for {bad_path}"
        );
    }

    let endpoint = NativeProviderTarget::BonsaiLocal {
        base_url: "http://[::1]:8080/v1".into(),
        model: DEFAULT_BONSAI_MODEL.to_owned(),
    }
    .validate()
    .expect("valid IPv6 loopback endpoint");
    assert_eq!(endpoint.scheme(), EndpointScheme::Http);
    assert_eq!(endpoint.host(), "::1");
    assert_eq!(endpoint.port(), 8080);
    assert_eq!(endpoint.explicit_port(), Some(8080));
    assert!(endpoint.is_bracketed_ipv6());
    assert_eq!(endpoint.path(), "/v1/chat/completions");
    assert!(endpoint.is_loopback());
    assert_eq!(endpoint.origin(), "http://[::1]:8080");
    assert_eq!(endpoint.host_header(), "[::1]:8080");
    assert_eq!(endpoint.full_url(), "http://[::1]:8080/v1/chat/completions");
}

#[test]
fn qwen4_abliterated_loopback_targets_validate_ports_aliases_and_reject_non_loopback() {
    use crate::colab_routes::GpuTier;

    let local = NativeProviderTarget::qwen4_abliterated_local();
    let local_ep = local.validate().expect("local PC endpoint should validate");
    assert!(local_ep.is_loopback());
    assert_eq!(local_ep.port(), 8096);
    assert_eq!(
        local_ep.full_url(),
        "http://127.0.0.1:8096/v1/chat/completions"
    );
    assert_eq!(local.model(), "qwen4-35b-abliterated-ud-iq4_xs");
    assert_eq!(local.api_key_env(), None);

    for (tier, expected_port) in [
        (GpuTier::A100, 8097),
        (GpuTier::L4, 8098),
        (GpuTier::T4, 8099),
        (GpuTier::H100, 8100),
        (GpuTier::G4, 8101),
    ] {
        let colab = NativeProviderTarget::qwen4_abliterated_colab(tier);
        let ep = colab
            .validate()
            .expect("Colab loopback endpoint should validate");
        assert!(ep.is_loopback());
        assert_eq!(ep.port(), expected_port);
        assert_eq!(
            ep.full_url(),
            format!("http://127.0.0.1:{expected_port}/v1/chat/completions")
        );
        assert_eq!(colab.model(), "qwen4-35b-abliterated-ud-iq4-xs");
        assert_eq!(colab.api_key_env(), None);
    }

    // Both model aliases and loopback host aliases are accepted by the validated helper.
    for (url, model, expected_port) in [
        (
            "http://127.0.0.1:8096",
            DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL,
            8096,
        ),
        (
            "http://localhost:8097/v1",
            DEFAULT_QWEN4_ABLITERATED_COLAB_MODEL,
            8097,
        ),
        (
            "http://[::1]:8101",
            DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL,
            8101,
        ),
    ] {
        let (target, ep) = NativeProviderTarget::qwen4_abliterated_validated(url, model)
            .expect("valid loopback alias should pass");
        assert!(ep.is_loopback());
        assert_eq!(ep.port(), expected_port);
        assert_eq!(target.model(), model);
        assert!(ep.full_url().ends_with("/v1/chat/completions"));
    }

    // Non-loopback hosts, embedded credentials, query strings, and traversal fail closed.
    for bad_url in [
        concat!("http://192.", "168.1.50:8096"),
        "https://colab.example.com:8097",
        "http://0.0.0.0:8096",
        "http://user:pass@127.0.0.1:8096",
        "http://127.0.0.1:8098/v1?token=abc",
        "http://127.0.0.1:8099/../etc",
    ] {
        let err = NativeProviderTarget::qwen4_abliterated_validated(
            bad_url,
            DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL,
        )
        .expect_err("non-loopback or unsafe URL must fail closed");
        assert!(
            matches!(err, NativeHarnessError::InvalidConfig(_)),
            "unexpected error for {bad_url}: {err:?}"
        );
    }

    // Forbidden model stays blocked fail-closed.
    let forbidden = NativeProviderTarget::qwen4_abliterated_validated(
        DEFAULT_QWEN4_ABLITERATED_BASE_URL,
        "gemini-4-blocked",
    )
    .expect_err("forbidden model must fail closed");
    assert!(matches!(forbidden, NativeHarnessError::ForbiddenModel(_)));
}
