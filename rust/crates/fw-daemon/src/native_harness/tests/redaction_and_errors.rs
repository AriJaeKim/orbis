use super::*;

#[test]
fn non_200_error_response_redacts_bearer_token_and_raw_secrets() {
    let sk_token = ["sk", "-proj-", "topsecret1234567890abcd"].concat();
    let custom_token = "custom-opaque-bearer-987654321";
    let err_body = serde_json::json!({
        "error": {
            "message": format!("Unauthorized for Bearer {sk_token} and token {custom_token}")
        }
    })
    .to_string();

    let raw_response = format!(
        "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        err_body.len(),
        err_body
    )
    .into_bytes();

    let (base_url, server) = spawn_one_shot_server(raw_response);

    // Route via LoopbackHttpTransport directly with an active bearer secret to verify
    // real TCP 401 + redaction end-to-end.
    let transport = LoopbackHttpTransport::default();
    let endpoint = NativeProviderTarget::BonsaiLocal {
        base_url,
        model: DEFAULT_BONSAI_MODEL.to_owned(),
    }
    .validate()
    .expect("valid loopback endpoint");
    let active_secret = SecretValue::new(custom_token).expect("secret");
    let req = ChatTransportRequest {
        endpoint,
        body_json: b"{}".to_vec(),
        authorization_bearer: Some(active_secret.clone()),
        extra_headers: Vec::new(),
        max_response_bytes: MAX_RESPONSE_BYTES,
        deadline: Instant::now() + DEFAULT_REQUEST_TIMEOUT,
    };

    let resp = transport
        .post_chat_completions(&req)
        .expect("HTTP 401 received");
    let wire = server.join().expect("server thread");
    let wire_str = String::from_utf8(wire).expect("utf8 wire");
    assert!(wire_str.contains(&format!("Authorization: Bearer {custom_token}\r\n")));
    assert_eq!(resp.status, 401);

    let raw_summary = extract_http_error_summary(resp.status, &resp.body);
    assert_eq!(raw_summary, "upstream HTTP 401 (body omitted)");
    let safe_summary = sanitize_error_text(&raw_summary, Some(&active_secret));
    assert!(!safe_summary.contains(&sk_token));
    assert!(!safe_summary.contains(custom_token));
    assert!(!safe_summary.contains("Unauthorized"));

    // Also exercise full NativeHarnessRunner error path for a BYOK target with mock transport.
    struct ErrorEchoTransport {
        status: u16,
        body: Vec<u8>,
    }
    impl ChatTransport for ErrorEchoTransport {
        fn forbids_cross_origin_redirects(&self) -> bool {
            true
        }

        fn validates_resolved_peer_addresses(&self) -> bool {
            true
        }

        fn post_chat_completions(
            &self,
            _request: &ChatTransportRequest,
        ) -> Result<ChatTransportResponse, NativeHarnessError> {
            Ok(ChatTransportResponse {
                status: self.status,
                body: self.body.clone(),
            })
        }
    }

    let secrets = MapSecretProvider::new()
        .with_secret("OPENAI_API_KEY", custom_token)
        .expect("insert secret");
    let runner = NativeHarnessRunner::with_transport_and_secrets(
        ErrorEchoTransport {
            status: 401,
            body: err_body.into_bytes(),
        },
        secrets.clone(),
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
        .expect_err("401 must error");

    assert_eq!(
        err,
        NativeHarnessError::HttpStatus {
            status: 401,
            message: "upstream HTTP 401 (body omitted)".into(),
        }
    );
    let rendered = format!("{err} | {err:?}");
    assert!(
        !rendered.contains(&sk_token),
        "raw sk token leaked: {rendered}"
    );
    assert!(
        !rendered.contains(custom_token),
        "bearer token leaked: {rendered}"
    );

    // Raw non-JSON error body must never be echoed.
    let raw_html_runner = NativeHarnessRunner::with_transport_and_secrets(
        ErrorEchoTransport {
            status: 502,
            body: format!("<html>Bad Gateway: internal-host {custom_token}</html>")
                .into_bytes(),
        },
        secrets.clone(),
    );
    let raw_err = raw_html_runner
        .complete(&NativeChatRequest::new(
            NativeProviderTarget::OpenAiApiKey {
                base_url: "https://api.openai.com/v1".into(),
                model: "gpt-4.1-mini".into(),
                api_key_env: "OPENAI_API_KEY".into(),
            },
            vec![ChatMessage::user("hi")],
        ))
        .expect_err("502 must error");
    assert_eq!(
        raw_err,
        NativeHarnessError::HttpStatus {
            status: 502,
            message: "upstream HTTP 502 (body omitted)".into(),
        }
    );

    // Structured safe { error: { type, code } } identifiers are preserved while omitting message.
    let structured_body = serde_json::json!({
        "error": {
            "type": "invalid_request_error",
            "code": "invalid_api_key",
            "message": format!("raw secret {sk_token} must never be echoed")
        }
    })
    .to_string();
    let structured_runner = NativeHarnessRunner::with_transport_and_secrets(
        ErrorEchoTransport {
            status: 401,
            body: structured_body.into_bytes(),
        },
        secrets,
    );
    let structured_err = structured_runner
        .complete(&NativeChatRequest::new(
            NativeProviderTarget::OpenAiApiKey {
                base_url: "https://api.openai.com/v1".into(),
                model: "gpt-4.1-mini".into(),
                api_key_env: "OPENAI_API_KEY".into(),
            },
            vec![ChatMessage::user("hi")],
        ))
        .expect_err("structured 401 must error");
    assert_eq!(
        structured_err,
        NativeHarnessError::HttpStatus {
            status: 401,
            message: "error.type=invalid_request_error, error.code=invalid_api_key".into(),
        }
    );

    // Unsafe error.type / error.code values (spaces, raw secrets, overlong) are omitted.
    let unsafe_id_body = serde_json::json!({
        "error": {
            "type": format!("bad type with spaces {sk_token}"),
            "code": sk_token
        }
    })
    .to_string();
    assert_eq!(
        extract_http_error_summary(400, unsafe_id_body.as_bytes()),
        "upstream HTTP 400 (body omitted)"
    );
}

#[test]
fn debug_and_display_impls_redact_secrets() {
    let raw_secret = ["sk", "-proj-", "neverlogthissecret999"].concat();
    let secret = SecretValue::new(raw_secret.clone()).expect("secret");

    assert_eq!(format!("{secret:?}"), REDACTED);
    assert_eq!(format!("{secret}"), REDACTED);
    assert!(!format!("{secret:?}").contains(&raw_secret));

    let endpoint = NativeProviderTarget::OpenAiApiKey {
        base_url: "https://api.openai.com/v1".into(),
        model: "gpt-4.1-mini".into(),
        api_key_env: "OPENAI_API_KEY".into(),
    }
    .validate()
    .expect("valid https endpoint");

    let transport_req = ChatTransportRequest {
        endpoint,
        body_json: b"{}".to_vec(),
        authorization_bearer: Some(secret),
        extra_headers: Vec::new(),
        max_response_bytes: MAX_RESPONSE_BYTES,
        deadline: Instant::now() + DEFAULT_REQUEST_TIMEOUT,
    };
    let req_dbg = format!("{transport_req:?}");
    assert!(!req_dbg.contains(&raw_secret));
    assert!(req_dbg.contains(REDACTED));

    let secrets = MapSecretProvider::new()
        .with_secret("OPENAI_API_KEY", raw_secret.clone())
        .expect("insert");
    let map_dbg = format!("{secrets:?}");
    assert!(!map_dbg.contains(&raw_secret));
    assert!(map_dbg.contains("OPENAI_API_KEY"));
}

#[test]
fn response_debug_and_all_error_paths_redact_secrets_and_bodies() {
    let raw_secret = ["sk", "-proj-", "topsecretbody999888777666"].concat();
    let active_secret = SecretValue::new("opaque-active-secret-555444333").expect("secret");

    // 1. ChatTransportResponse::Debug omits raw body bytes.
    let resp = ChatTransportResponse {
        status: 401,
        body: format!("echoed secret {raw_secret}").into_bytes(),
    };
    let resp_dbg = format!("{resp:?}");
    assert!(resp_dbg.contains("body_len:"));
    assert!(resp_dbg.contains("\"<redacted>\""));
    assert!(!resp_dbg.contains(&raw_secret));
    assert!(!resp_dbg.contains("echoed secret"));

    // 2. Untrusted HTTP version error uses fixed diagnostic (never echoes raw version).
    let bad_version_resp = format!("BADVER-{raw_secret} 200 OK\r\n\r\n").into_bytes();
    let err = parse_response_headers(&bad_version_resp, MAX_RESPONSE_BYTES)
        .expect_err("invalid HTTP version must fail");
    let rendered = format!("{err} | {err:?}");
    assert!(matches!(err, NativeHarnessError::ProtocolError(_)));
    assert!(!rendered.contains(&raw_secret));
    assert!(!rendered.contains("BADVER"));

    // 3. SecretProvider errors never propagate raw provider error text.
    struct LeakySecretProvider {
        leak: String,
    }
    impl SecretProvider for LeakySecretProvider {
        fn get_secret(
            &self,
            _env_name: &str,
        ) -> Result<Option<SecretValue>, NativeHarnessError> {
            Err(NativeHarnessError::TransportIo(format!(
                "vault backend failed for Bearer {}",
                self.leak
            )))
        }
    }
    struct CertifiedNoopTransport;
    impl ChatTransport for CertifiedNoopTransport {
        fn forbids_cross_origin_redirects(&self) -> bool {
            true
        }

        fn validates_resolved_peer_addresses(&self) -> bool {
            true
        }

        fn post_chat_completions(
            &self,
            _request: &ChatTransportRequest,
        ) -> Result<ChatTransportResponse, NativeHarnessError> {
            unreachable!("must fail during secret lookup");
        }
    }
    let runner = NativeHarnessRunner::with_transport_and_secrets(
        CertifiedNoopTransport,
        LeakySecretProvider {
            leak: raw_secret.clone(),
        },
    );
    let secret_err = runner
        .complete(&NativeChatRequest::new(
            NativeProviderTarget::OpenAiApiKey {
                base_url: "https://api.openai.com/v1".into(),
                model: "gpt-4.1-mini".into(),
                api_key_env: "OPENAI_API_KEY".into(),
            },
            vec![ChatMessage::user("hi")],
        ))
        .expect_err("secret lookup failure must error");
    let secret_err_rendered = format!("{secret_err} | {secret_err:?}");
    assert!(matches!(secret_err, NativeHarnessError::InvalidConfig(_)));
    assert!(!secret_err_rendered.contains(&raw_secret));
    assert!(!secret_err_rendered.contains("vault backend"));

    // 4. sanitize_error scrubs EVERY text-carrying error variant.
    let leak_msg = format!(
        "failed with {} and Bearer {} and {}",
        active_secret.expose(),
        raw_secret,
        raw_secret
    );
    let variants = [
        NativeHarnessError::InvalidConfig(leak_msg.clone()),
        NativeHarnessError::ForbiddenModel(leak_msg.clone()),
        NativeHarnessError::MissingSecret {
            env_var: leak_msg.clone(),
        },
        NativeHarnessError::UnsupportedTransport(leak_msg.clone()),
        NativeHarnessError::TransportIo(leak_msg.clone()),
        NativeHarnessError::ProtocolError(leak_msg.clone()),
        NativeHarnessError::HttpStatus {
            status: 500,
            message: leak_msg.clone(),
        },
        NativeHarnessError::InvalidResponse(leak_msg),
    ];
    for variant in variants {
        let sanitized = sanitize_error(variant, Some(&active_secret));
        let text = format!("{sanitized} | {sanitized:?}");
        assert!(
            !text.contains(active_secret.expose()),
            "active secret leaked in {text}"
        );
        assert!(!text.contains(&raw_secret), "raw secret leaked in {text}");
        assert!(
            text.contains(REDACTED),
            "expected redaction marker in {text}"
        );
    }

    // 5. Public target/request/response Debug output is metadata-only: an invalid target with
    //    a pasted key in `api_key_env`/`base_url`, a request carrying the sentinel in message
    //    content, and a parsed response echoing it must never print the sentinel.
    let invalid_target = NativeProviderTarget::OpenAiApiKey {
        base_url: format!("https://api.openai.com/v1?key={raw_secret}"),
        model: "gpt-4.1-mini".into(),
        api_key_env: raw_secret.clone(),
    };
    assert!(invalid_target.validate().is_err());
    let chat_req = NativeChatRequest::new(
        invalid_target.clone(),
        vec![
            ChatMessage::system("be terse"),
            ChatMessage::user(format!("my key is {raw_secret}")),
        ],
    )
    .with_max_tokens(16);
    let parsed = parse_chat_completions_response(
        serde_json::json!({
            "model": format!("model-{raw_secret}"),
            "choices": [{
                "message": { "role": "assistant", "content": format!("echo {raw_secret}") },
                "finish_reason": format!("stop-{raw_secret}")
            }]
        })
        .to_string()
        .as_bytes(),
        "gpt-4.1-mini",
        false,
    )
    .expect("parsed response");
    assert!(parsed.content.contains(&raw_secret));
    for rendered in [
        format!("{invalid_target:?}"),
        format!("{invalid_target:#?}"),
        format!("{chat_req:?}"),
        format!("{chat_req:#?}"),
        format!("{parsed:?}"),
        format!("{parsed:#?}"),
    ] {
        assert!(
            !rendered.contains(&raw_secret),
            "sentinel leaked in {rendered}"
        );
        assert!(
            !rendered.contains("api.openai.com"),
            "URL leaked in {rendered}"
        );
        assert!(
            !rendered.contains("my key is"),
            "content leaked in {rendered}"
        );
        assert!(!rendered.contains("echo "), "content leaked in {rendered}");
    }
    assert!(format!("{invalid_target:?}").contains("OpenAiApiKey"));
    assert!(format!("{chat_req:?}").contains("messages_count: 2"));
    assert!(format!("{parsed:?}").contains("content_len"));
}
