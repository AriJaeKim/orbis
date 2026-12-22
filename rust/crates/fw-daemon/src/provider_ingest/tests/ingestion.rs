use super::*;
use crate::http::SCHEMA_VERSION;

#[test]
fn mock_transport_capability_and_speed_ingestion() {
    let dir = temp_root("fw-provider-ingest-mock");
    let store = CustomProviderStore::new(&dir);
    let secret_val = concat!("sk-or-v1-", "testmockkey", "1234567890abcdef");
    let secrets: Arc<dyn SecretLookup> =
        Arc::new(MapSecretLookup::default().with("OR_KEY", secret_val));

    store
        .upsert(
            UpsertCustomProviderRequest {
                id: "or-custom".into(),
                display_name: "OpenRouter Test".into(),
                kind: CustomProviderKind::Openrouter,
                base_url: "https://openrouter.ai/api/v1".into(),
                api_key_env: Some("OR_KEY".into()),
                default_model: None,
                ingested_models: None,
            },
            fixed_now(),
        )
        .unwrap();

    let mock = Arc::new(MockTransport::new(|req| {
        if req.method == HttpMethod::Get && req.url == "https://openrouter.ai/api/v1/models" {
            let payload = serde_json::to_vec(&json!({
                "data": [
                    {
                        "id": "gemini-4-blocked",
                        "context_length": 1000000
                    },
                    {
                        "id": "anthropic/claude-opus-4",
                        "context_length": 200000,
                        "architecture": {"input_modalities": ["text", "image"]},
                        "supported_parameters": ["tools", "reasoning", "response_format"]
                    },
                    {
                        "id": "meta-llama/llama-3.3-70b-instruct",
                        "context_length": 131072
                    },
                    {
                        "id": "qwen/qwen3-32b",
                        "context_length": 65536
                    }
                ]
            }))
            .unwrap();
            return Ok(TransportResponse {
                status: 200,
                body: payload,
                ttft_ms: 15.0,
                total_ms: 25.0,
            });
        }

        assert_eq!(req.method, HttpMethod::Post);
        assert_eq!(req.url, "https://openrouter.ai/api/v1/chat/completions");
        let parsed: Value = serde_json::from_slice(&req.body).unwrap();
        let model = parsed["model"].as_str().unwrap();

        // Simulate llama-3.3 rejecting tool-calling probe while supporting JSON mode.
        if model == "meta-llama/llama-3.3-70b-instruct" && parsed.get("tools").is_some() {
            return Ok(TransportResponse {
                status: 400,
                body: br#"{"error":"tools not supported"}"#.to_vec(),
                ttft_ms: 10.0,
                total_ms: 12.0,
            });
        }

        let resp_body = if model == "anthropic/claude-opus-4" {
            serde_json::to_vec(&json!({
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "content": "OK",
                        "reasoning_content": "checking"
                    }
                }],
                "usage": {"prompt_tokens": 24, "completion_tokens": 12}
            }))
            .unwrap()
        } else {
            serde_json::to_vec(&json!({
                "choices": [{
                    "message": {"role": "assistant", "content": "OK"}
                }],
                "usage": {"completion_tokens": 10}
            }))
            .unwrap()
        };

        Ok(TransportResponse {
            status: 200,
            body: resp_body,
            ttft_ms: 48.25,
            total_ms: 200.0,
        })
    }));

    let transport: Arc<dyn ProviderIngestTransport> = mock.clone();
    let status = json!({});
    let providers = json!({});
    let snap = Snapshot {
        status: &status,
        providers: &providers,
    };
    let tok = bearer();

    // Cap sample_models to 2 (out of 3 allowed + 1 denied).
    let ingest_body = serde_json::to_vec(&json!({
        "provider_id": "or-custom",
        "sample_models": 2,
        "run_speed_probe": true
    }))
    .unwrap();
    let resp = route_with_custom_providers(
        &http_req(
            "POST",
            PROVIDER_INGEST_PATH,
            Some(&ingest_body),
            Some(TEST_TOKEN),
        ),
        &snap,
        Some(&store),
        Some(&transport),
        Some(&secrets),
        Some(&tok),
        fixed_now(),
    );
    assert_eq!(resp.status, 200);
    let report: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(report["schema_version"], SCHEMA_VERSION);
    assert_eq!(report["provider_id"], "or-custom");
    assert_eq!(report["model_source"], "endpoint_models");
    assert_eq!(report["sample_models_cap"], 2);
    assert_eq!(report["run_speed_probe"], true);
    let registered = store.registry.list().unwrap();
    assert!(registered.is_empty(), "slash IDs stay outside the registry");
    assert_eq!(report["discovered_count"], 3);
    assert_eq!(report["skipped_denied_count"], 1);
    assert_eq!(report["ingested_count"], 2);
    assert_eq!(report["api_key_status"], "redacted");
    assert!(
        !std::str::from_utf8(&resp.body)
            .unwrap()
            .contains(secret_val)
    );

    let models = report["ingested_models"].as_array().unwrap();
    assert_eq!(models.len(), 2);

    // First model: claude-opus-4 -> full capabilities + 5 effort levels + 12 tok / 0.2s = 60 tok/s
    assert_eq!(models[0]["id"], "anthropic/claude-opus-4");
    assert_eq!(models[0]["ttft_ms"], 48.25);
    assert_eq!(models[0]["tokens_per_sec"], 60.0);
    assert_eq!(models[0]["supports_tools"], true);
    assert_eq!(models[0]["supports_json_mode"], true);
    assert_eq!(models[0]["supports_vision"], true);
    assert_eq!(models[0]["supports_thinking"], true);
    assert_eq!(models[0]["context_window"], 200000);
    assert_eq!(
        models[0]["effort_levels"],
        json!(["low", "medium", "high", "xhigh", "max"])
    );

    // Second model: llama-3.3 -> tools false (from 400 probe), json_mode true, 10 tok / 0.2s = 50 tok/s
    assert_eq!(models[1]["id"], "meta-llama/llama-3.3-70b-instruct");
    assert_eq!(models[1]["ttft_ms"], 48.25);
    assert_eq!(models[1]["tokens_per_sec"], 50.0);
    assert_eq!(models[1]["supports_tools"], false);
    assert_eq!(models[1]["supports_json_mode"], true);
    assert_eq!(models[1]["supports_vision"], false);
    assert_eq!(models[1]["supports_thinking"], false);
    assert_eq!(models[1]["context_window"], 131072);
    assert_eq!(models[1]["effort_levels"], json!(["low", "medium", "high"]));

    // Verify persisted back into custom-providers.json without raw secrets.
    let reloaded = CustomProviderStore::new(&dir)
        .get("or-custom")
        .unwrap()
        .unwrap();
    assert_eq!(reloaded.ingested_models.len(), 2);
    assert_eq!(
        reloaded.default_model.as_deref(),
        Some("anthropic/claude-opus-4")
    );
    assert!(reloaded.last_ingested_at.is_some());
    let disk = fs::read_to_string(store.path()).unwrap();
    assert!(!disk.contains(secret_val));

    // Verify Authorization header was forwarded to transport (and only in memory).
    let calls = mock.recorded_calls();
    assert_eq!(calls.len(), 7); // 1 GET /models + 2 * (speed + tools + json)
    assert!(
        calls[0]
            .headers
            .iter()
            .any(|(k, v)| k == "Authorization" && v == &format!("Bearer {secret_val}"))
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn ingest_enforces_sample_cap_and_supports_explicit_ids_without_speed_probe() {
    let dir = temp_root("fw-provider-ingest-cap");
    let store = CustomProviderStore::new(&dir);
    let secrets: Arc<dyn SecretLookup> = Arc::new(MapSecretLookup::default());

    store
        .upsert(
            UpsertCustomProviderRequest {
                id: "local-llama".into(),
                display_name: "Local Llama".into(),
                kind: CustomProviderKind::Llamacpp,
                base_url: "http://127.0.0.1:8089".into(),
                api_key_env: None,
                default_model: None,
                ingested_models: None,
            },
            fixed_now(),
        )
        .unwrap();

    let mock = Arc::new(MockTransport::new(|_req| {
        panic!(
            "transport must not be called when model_ids are provided and run_speed_probe is false"
        );
    }));
    let transport: Arc<dyn ProviderIngestTransport> = mock.clone();

    // Reject sample_models > 5 and 0.
    for bad_cap in [0usize, 6, 100] {
        let err = ingest_provider_models(
            &store,
            ProviderIngestRequest {
                provider_id: "local-llama".into(),
                sample_models: Some(SampleModelsSpec::Limit(bad_cap)),
                model_ids: None,
                run_speed_probe: false,
            },
            transport.as_ref(),
            secrets.as_ref(),
            fixed_now(),
        )
        .unwrap_err();
        assert_eq!(
            err,
            ProviderIngestError::InvalidInput("sample_models_out_of_range")
        );
    }

    // Reject >5 explicit models.
    let err = ingest_provider_models(
        &store,
        ProviderIngestRequest {
            provider_id: "local-llama".into(),
            sample_models: Some(SampleModelsSpec::Models(vec![
                "m1".into(),
                "m2".into(),
                "m3".into(),
                "m4".into(),
                "m5".into(),
                "m6".into(),
            ])),
            model_ids: None,
            run_speed_probe: false,
        },
        transport.as_ref(),
        secrets.as_ref(),
        fixed_now(),
    )
    .unwrap_err();
    assert_eq!(
        err,
        ProviderIngestError::InvalidInput("sample_models_out_of_range")
    );

    // Succeed with explicit model IDs and run_speed_probe: false (zero HTTP calls).
    let report = ingest_provider_models(
        &store,
        ProviderIngestRequest {
            provider_id: "local-llama".into(),
            sample_models: Some(SampleModelsSpec::Models(vec![
                "bonsai-2.5-27b".into(),
                "qwen4-35b-abliterated".into(),
            ])),
            model_ids: None,
            run_speed_probe: false,
        },
        transport.as_ref(),
        secrets.as_ref(),
        fixed_now(),
    )
    .unwrap();
    assert_eq!(report.model_source, "provided_ids");
    assert_eq!(report.ingested_count, 2);
    assert!(mock.recorded_calls().is_empty());
    assert_eq!(report.ingested_models[0].ttft_ms, None);
    assert_eq!(report.ingested_models[0].tokens_per_sec, None);
    assert!(!report.ingested_models[0].speed_probed);
    assert_eq!(
        report.ingested_models[1].effort_levels,
        vec!["low", "medium", "high", "xhigh", "max"]
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn anthropic_compatible_uses_x_api_key_and_messages_endpoint() {
    let dir = temp_root("fw-provider-ingest-anthropic");
    let store = CustomProviderStore::new(&dir);
    let secret_val = concat!("sk-ant-", "mockanthropic", "secret1234567890");
    let secrets: Arc<dyn SecretLookup> =
        Arc::new(MapSecretLookup::default().with("ANTHROPIC_CUSTOM_KEY", secret_val));

    store
        .upsert(
            UpsertCustomProviderRequest {
                id: "anthro-proxy".into(),
                display_name: "Anthropic Proxy".into(),
                kind: CustomProviderKind::AnthropicCompatible,
                base_url: "https://api.anthropic.com".into(),
                api_key_env: Some("ANTHROPIC_CUSTOM_KEY".into()),
                default_model: None,
                ingested_models: None,
            },
            fixed_now(),
        )
        .unwrap();

    let mock = Arc::new(MockTransport::new(|req| {
        assert!(
            req.headers
                .iter()
                .any(|(k, v)| k == "anthropic-version" && v == ANTHROPIC_API_VERSION)
        );
        assert!(req.headers.iter().any(|(k, _)| k == "x-api-key"));
        assert!(!req.headers.iter().any(|(k, _)| k == "Authorization"));
        if req.method == HttpMethod::Get {
            assert_eq!(req.url, "https://api.anthropic.com/v1/models");
            return Ok(TransportResponse {
                status: 200,
                body: br#"{"data":[{"id":"claude-sonnet-4-5"}]}"#.to_vec(),
                ttft_ms: 10.0,
                total_ms: 15.0,
            });
        }
        assert_eq!(req.url, "https://api.anthropic.com/v1/messages");
        Ok(TransportResponse {
            status: 200,
            body: serde_json::to_vec(&json!({
                "content": [
                    {"type": "thinking", "thinking": "brief"},
                    {"type": "text", "text": "OK"}
                ],
                "usage": {"output_tokens": 8}
            }))
            .unwrap(),
            ttft_ms: 55.0,
            total_ms: 100.0,
        })
    }));

    let report = ingest_provider_models(
        &store,
        ProviderIngestRequest {
            provider_id: "anthro-proxy".into(),
            sample_models: Some(SampleModelsSpec::Limit(2)),
            model_ids: None,
            run_speed_probe: true,
        },
        mock.as_ref(),
        secrets.as_ref(),
        fixed_now(),
    )
    .unwrap();

    assert_eq!(report.ingested_count, 1);
    let p = &report.ingested_models[0];
    assert_eq!(p.id, "claude-sonnet-4-5");
    assert_eq!(p.ttft_ms, Some(55.0));
    assert_eq!(p.tokens_per_sec, Some(80.0));
    assert!(p.supports_tools);
    assert!(p.supports_vision);
    assert!(p.supports_thinking);
    assert_eq!(p.context_window, Some(200_000));
    assert_eq!(
        p.effort_levels,
        vec!["low", "medium", "high", "xhigh", "max"]
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn claude_56_custom_ingest_scopes_efforts_and_respects_reasoning_disabled() {
    let dir = temp_root("fw-provider-ingest-claude56-scope");
    let store = CustomProviderStore::new(&dir);
    let secrets: Arc<dyn SecretLookup> = Arc::new(MapSecretLookup::default());

    store
        .upsert(
            UpsertCustomProviderRequest {
                id: "or-claude56".into(),
                display_name: "OpenRouter Proxy".into(),
                kind: CustomProviderKind::Openrouter,
                base_url: "https://openrouter.ai/api/v1".into(),
                api_key_env: None,
                default_model: None,
                ingested_models: None,
            },
            fixed_now(),
        )
        .unwrap();
    store
        .upsert(
            UpsertCustomProviderRequest {
                id: "anthro-claude56".into(),
                display_name: "Anthropic Proxy".into(),
                kind: CustomProviderKind::AnthropicCompatible,
                base_url: "https://api.anthropic.com".into(),
                api_key_env: None,
                default_model: None,
                ingested_models: None,
            },
            fixed_now(),
        )
        .unwrap();

    let mock = Arc::new(MockTransport::new(|req| {
        assert_eq!(req.method, HttpMethod::Get);
        let body = if req.url == "https://openrouter.ai/api/v1/models" {
            serde_json::to_vec(&json!({
                "data": [{ "id": "claude-opus-5-6" }]
            }))
            .unwrap()
        } else {
            serde_json::to_vec(&json!({
                "data": [
                    { "id": "claude-opus-5-6" },
                    { "id": "claude-sonnet-5-6", "capabilities": { "reasoning_effort": false } }
                ]
            }))
            .unwrap()
        };
        Ok(TransportResponse {
            status: 200,
            body,
            ttft_ms: 10.0,
            total_ms: 15.0,
        })
    }));

    // Non-Claude custom provider must not synthesize CLAUDE_56_EFFORTS / ultrathink.
    let or_report = ingest_provider_models(
        &store,
        ProviderIngestRequest {
            provider_id: "or-claude56".into(),
            sample_models: Some(SampleModelsSpec::Limit(4)),
            model_ids: None,
            run_speed_probe: false,
        },
        mock.as_ref(),
        secrets.as_ref(),
        fixed_now(),
    )
    .unwrap();
    assert_eq!(or_report.ingested_models.len(), 1);
    assert_eq!(
        or_report.ingested_models[0].effort_levels,
        vec!["low", "medium", "high", "xhigh", "max"]
    );

    // AnthropicCompatible provider gets CLAUDE_56_EFFORTS unless reasoning_effort: false is set.
    let anthro_report = ingest_provider_models(
        &store,
        ProviderIngestRequest {
            provider_id: "anthro-claude56".into(),
            sample_models: Some(SampleModelsSpec::Limit(4)),
            model_ids: None,
            run_speed_probe: false,
        },
        mock.as_ref(),
        secrets.as_ref(),
        fixed_now(),
    )
    .unwrap();
    assert_eq!(anthro_report.ingested_models.len(), 2);
    let opus = anthro_report
        .ingested_models
        .iter()
        .find(|m| m.id == "claude-opus-5-6")
        .unwrap();
    assert_eq!(
        opus.effort_levels,
        fw_core::direct_cli_runner::CLAUDE_56_EFFORTS
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    );
    let sonnet = anthro_report
        .ingested_models
        .iter()
        .find(|m| m.id == "claude-sonnet-5-6")
        .unwrap();
    assert_eq!(sonnet.supports_reasoning_effort, Some(false));
    assert!(sonnet.effort_levels.is_empty());
    let reloaded_anthro = CustomProviderStore::new(&dir)
        .get("anthro-claude56")
        .unwrap()
        .unwrap();
    let persisted_sonnet = reloaded_anthro
        .ingested_models
        .iter()
        .find(|m| m.id == "claude-sonnet-5-6")
        .unwrap();
    assert_eq!(persisted_sonnet.supports_reasoning_effort, Some(false));
    assert!(persisted_sonnet.effort_levels.is_empty());

    // Third-party AnthropicCompatible gateway and unreserved claudeagent* custom IDs must NOT
    // receive official Claude-only defaults unless they advertise explicit effort levels.
    for (id, kind, base_url) in [
        (
            "anthro-gateway",
            CustomProviderKind::AnthropicCompatible,
            "https://gateway.example.com/v1",
        ),
        (
            "claudeagent_proxy",
            CustomProviderKind::OpenaiCompatible,
            "https://proxy.example.com/v1",
        ),
        (
            "claudeagent_spoof",
            CustomProviderKind::AnthropicCompatible,
            "https://api.anthropic.com.evil.example/v1",
        ),
    ] {
        store
            .upsert(
                UpsertCustomProviderRequest {
                    id: id.into(),
                    display_name: id.into(),
                    kind,
                    base_url: base_url.into(),
                    api_key_env: None,
                    default_model: None,
                    ingested_models: None,
                },
                fixed_now(),
            )
            .unwrap();
    }

    let gateway_mock = Arc::new(MockTransport::new(|req| {
        assert_eq!(req.method, HttpMethod::Get);
        Ok(TransportResponse {
            status: 200,
            body: serde_json::to_vec(&json!({
                "data": [
                    { "id": "claude-opus-5-6" },
                    {
                        "id": "claude-sonnet-5-6",
                        "supported_effort_levels": ["low", "medium", "high", "ultrathink"]
                    }
                ]
            }))
            .unwrap(),
            ttft_ms: 10.0,
            total_ms: 15.0,
        })
    }));

    for id in ["anthro-gateway", "claudeagent_proxy", "claudeagent_spoof"] {
        let rep = ingest_provider_models(
            &store,
            ProviderIngestRequest {
                provider_id: id.into(),
                sample_models: Some(SampleModelsSpec::Limit(4)),
                model_ids: None,
                run_speed_probe: false,
            },
            gateway_mock.as_ref(),
            secrets.as_ref(),
            fixed_now(),
        )
        .unwrap();
        let gw_opus = rep
            .ingested_models
            .iter()
            .find(|m| m.id == "claude-opus-5-6")
            .unwrap();
        assert_eq!(
            gw_opus.effort_levels,
            vec!["low", "medium", "high", "xhigh", "max"],
            "{id} must not synthesize Claude-only ultrathink without explicit evidence"
        );
        let gw_sonnet = rep
            .ingested_models
            .iter()
            .find(|m| m.id == "claude-sonnet-5-6")
            .unwrap();
        assert_eq!(
            gw_sonnet.effort_levels,
            vec!["low", "medium", "high", "ultrathink"],
            "{id} must honor explicit effort evidence"
        );
    }

    // Verify GET /v1/models/registry views for unreserved lowercase claudeagent* custom IDs
    // never receive official Claude 5.6 defaults (ultrathink, option_key, ultracode).
    let registered = store.registry.list().unwrap();
    for id in ["claudeagent_proxy", "claudeagent_spoof"] {
        let opus_view = registered
            .iter()
            .find(|m| m.provider_id == id && m.model_id == "claude-opus-5-6")
            .unwrap()
            .view();
        assert!(
            opus_view.get("supported_effort_levels").is_none(),
            "{id} opus view must not synthesize top-level supported_effort_levels"
        );
        assert!(
            opus_view["capabilities"]
                .get("supported_effort_levels")
                .is_none(),
            "{id} opus view must not synthesize capabilities.supported_effort_levels"
        );
        assert!(opus_view.get("default_effort").is_none(), "{id} opus");
        assert!(opus_view.get("option_key").is_none(), "{id} opus");
        assert!(opus_view.get("ultracode").is_none(), "{id} opus");

        let sonnet_view = registered
            .iter()
            .find(|m| m.provider_id == id && m.model_id == "claude-sonnet-5-6")
            .unwrap()
            .view();
        assert!(sonnet_view.get("supported_effort_levels").is_none(), "{id} sonnet");
        assert!(sonnet_view.get("default_effort").is_none(), "{id} sonnet");
        assert!(sonnet_view.get("option_key").is_none(), "{id} sonnet");
        assert!(sonnet_view.get("ultracode").is_none(), "{id} sonnet");
    }

    let _ = fs::remove_dir_all(&dir);
}
