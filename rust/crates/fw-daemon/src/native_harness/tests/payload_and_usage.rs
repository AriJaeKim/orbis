use super::*;

#[test]
fn positional_edits_reconstruct_order_and_duplicate_sections_byte_for_byte() {
    let sections = |names: &str| {
        names
            .chars()
            .map(|c| json!({"role":"system","content":c}))
            .collect::<Vec<_>>()
    };
    let hashes = |items: &[Value]| items.iter().map(fingerprint).collect::<Vec<_>>();
    for before in ["", "a", "aba", "abcd"] {
        let old = sections(before);
        for after in ["", "a", "aba", "abcd", "dcba", "abxcyd", "aaab"] {
            let new = sections(after);
            let patch = positional_patch(&hashes(&old), &hashes(&new), &new);
            let mut restored = Vec::new();
            if let Some(edits) = patch.as_array() {
                for edit in edits {
                    if edit.is_array() {
                        let start = edit[0].as_u64().unwrap() as usize;
                        let count = edit[1].as_u64().unwrap() as usize;
                        restored.extend_from_slice(&old[start..start + count]);
                    } else {
                        restored.push(edit.clone());
                    }
                }
            } else {
                restored.clone_from(&old);
            }
            assert_eq!(
                serde_json::to_vec(&restored).unwrap(),
                serde_json::to_vec(&new).unwrap()
            );
        }
    }
}

#[derive(Default)]
struct PrefixAdapter {
    receipt: Mutex<Option<String>>,
    sent: Mutex<Value>,
}

impl ChatTransport for PrefixAdapter {
    fn prefix_receipt(&self, _: &str) -> Option<String> {
        self.receipt.lock().unwrap().clone()
    }

    fn post_chat_completions(
        &self,
        request: &ChatTransportRequest,
    ) -> Result<ChatTransportResponse, NativeHarnessError> {
        let body: Value = serde_json::from_slice(&request.body_json).unwrap();
        if let Some(hash) = body["fw_prefix"]["digest"].as_str() {
            *self.receipt.lock().unwrap() = Some(hash.to_owned());
        }
        *self.sent.lock().unwrap() = body;
        Ok(ChatTransportResponse {
            status: 200,
            body: json!({"choices":[{"message":{"role":"assistant","content":"ok"}}]})
                .to_string()
                .into_bytes(),
        })
    }
}

#[test]
fn reversed_tools_have_identical_wire_bytes_and_prefix_digest() {
    let adapter = Arc::new(PrefixAdapter::default());
    *adapter.receipt.lock().unwrap() = Some(String::new());
    let runner = NativeHarnessRunner::new(adapter.clone(), Arc::new(EnvSecretProvider));
    let mut req = NativeChatRequest::new(
        NativeProviderTarget::default(),
        vec![ChatMessage::system("stable"), ChatMessage::user("question")],
    );
    req.prompt_window = Some("tool-order".into());
    req.tools = vec![
        json!({"name":"z"}),
        json!({"function":{"name":"b","description":"second"}}),
        json!({"name":"a"}),
        json!({"function":{"description":"first","name":"b"}}),
    ];
    runner.complete(&req).unwrap();
    let first = adapter.sent.lock().unwrap().clone();
    assert!(first["fw_prefix"]["digest"].is_string());
    assert_eq!(first["tools"][0]["name"], "a");
    assert_eq!(first["tools"][1]["function"]["description"], "first");
    assert_eq!(first["tools"][3]["name"], "z");
    req.tools.reverse();
    let reversed = build_chat_completions_payload(&req).unwrap();
    assert_eq!(
        serde_json::to_vec(&first["tools"]).unwrap(),
        serde_json::to_vec(&reversed["tools"]).unwrap()
    );
    runner.complete(&req).unwrap();
    let second = adapter.sent.lock().unwrap();
    assert_eq!(second["fw_prefix"]["digest"], first["fw_prefix"]["digest"]);
    assert_eq!(second["fw_prefix"]["tools"], Value::Null);
    assert!(second.get("tools").is_none());
}

#[test]
fn prompt_cache_key_is_window_scoped_and_only_sent_to_openai_chat() {
    let api = |url: &str| NativeProviderTarget::OpenAiApiKey {
        base_url: url.into(),
        model: "gpt-4.1-mini".into(),
        api_key_env: "OPENAI_API_KEY".into(),
    };
    let mut req = NativeChatRequest::new(
        api("https://api.openai.com/v1"),
        vec![ChatMessage::system("rules ".repeat(700)), ChatMessage::user("question")],
    );
    let payload = |req: &NativeChatRequest| build_chat_completions_payload(req).unwrap();
    assert!(payload(&req).get("prompt_cache_key").is_none());
    req.prompt_window = Some("/private/session-a".into());
    let first = payload(&req);
    let key = first["prompt_cache_key"].as_str().unwrap();
    assert!(key.starts_with("orbis:v1:"));
    assert_eq!(key.len(), "orbis:v1:".len() + 32);
    assert!(!first.to_string().contains("/private/session-a"));
    req.messages.push(ChatMessage::user("next"));
    assert_eq!(payload(&req)["prompt_cache_key"], first["prompt_cache_key"]);
    req.prompt_window = Some("/private/session-b".into());
    assert_ne!(payload(&req)["prompt_cache_key"], first["prompt_cache_key"]);
    for target in [
        NativeProviderTarget::default(),
        NativeProviderTarget::ollama_local("local"),
        NativeProviderTarget::GeminiVertexByok {
            base_url: "https://generativelanguage.googleapis.com/v1beta/openai".into(),
            model: "gemini".into(),
            api_key_env: "GEMINI_API_KEY".into(),
        },
        api("https://api.anthropic.com/v1"),
        api("https://api.openai.com.example.org/v1"),
        api("https://api.openai.com/other"),
        api("https://openrouter.ai/api/v1"),
    ] {
        req.target = target;
        assert!(payload(&req).get("prompt_cache_key").is_none());
    }
}

#[test]
fn threaded_prefix_requires_ack_and_replays_after_compaction_or_reset() {
    let adapter = Arc::new(PrefixAdapter::default());
    let runner = NativeHarnessRunner::new(adapter.clone(), Arc::new(EnvSecretProvider));
    let mut req = NativeChatRequest::new(
        NativeProviderTarget::default(),
        vec![
            ChatMessage::system("stable"),
            ChatMessage::system("policy"),
            ChatMessage::user("question"),
        ],
    );
    req.prompt_window = Some("thread-a".into());
    req.tools = vec![json!({"name":"a"}), json!({"name":"b"})];
    let send = |req: &NativeChatRequest| {
        runner.complete(req).unwrap();
        adapter.sent.lock().unwrap().clone()
    };
    let full = build_chat_completions_payload(&req).unwrap();
    assert_eq!(send(&req), full);
    *adapter.receipt.lock().unwrap() = Some(String::new());
    let first = send(&req);
    assert_eq!(first["messages"], full["messages"]);
    assert_eq!(first["tools"], full["tools"]);
    req.messages[2] = ChatMessage::user("next");
    let second = send(&req);
    assert_eq!(second["fw_prefix"]["base"], first["fw_prefix"]["digest"]);
    assert_eq!(second["fw_prefix"]["system"], Value::Null);
    assert_eq!(second["fw_prefix"]["tools"], Value::Null);
    assert_eq!(
        second["messages"],
        json!([{"role":"user","content":"next"}])
    );
    assert!(second.get("tools").is_none());
    req.tools.insert(1, json!({"name":"ab"}));
    assert_eq!(
        send(&req)["fw_prefix"]["tools"],
        json!([[0,1],{"name":"ab"},[1,1]])
    );
    req.tools.remove(0);
    assert_eq!(send(&req)["fw_prefix"]["tools"], json!([[1, 2]]));
    req.tools[1]["description"] = json!("new");
    req.messages[1] = ChatMessage::system("revised");
    let edited = send(&req);
    assert_eq!(
        edited["fw_prefix"]["tools"],
        json!([[0,1],{"name":"b","description":"new"}])
    );
    assert_eq!(
        edited["fw_prefix"]["system"],
        json!([[0,1],{"role":"system","content":"revised"}])
    );
    for receipt in ["", "v0:stale", "v1:wrong"] {
        *adapter.receipt.lock().unwrap() = Some(receipt.into());
        let replay = send(&req);
        assert_eq!(replay["messages"], json!(req.messages));
        assert_eq!(replay["tools"], json!(req.tools));
        assert!(replay["fw_prefix"].get("base").is_none());
    }
    req.prompt_window = Some("thread-b".into());
    assert_eq!(send(&req)["tools"], json!(req.tools));
    req.tools.clear();
    req.messages.drain(..2);
    let cleared = send(&req);
    assert_eq!(cleared["fw_prefix"]["tools"], json!([]));
    assert_eq!(cleared["fw_prefix"]["system"], json!([]));
}

#[test]
fn byok_usage_replay_prices_only_exact_observed_model_ids() {
    const REQUESTED: &str = "gpt-4.1-mini";
    let rates = |model: &str| match model {
        REQUESTED => Some([1.0, 2.0]),
        "gpt-4.1" => Some([3.0, 4.0]),
        _ => None,
    };
    let mut token_sum = 0;
    let mut unpriced_sum = 0;
    for (reported_model, observed_model, expected_cost) in [
        (Some(REQUESTED), Some(REQUESTED), Some(2.0)),
        (Some("gpt-4.1"), Some("gpt-4.1"), Some(5.0)),
        (None, None, None),
        (Some(" \t"), None, None),
        (Some("unknown-model"), Some("unknown-model"), None),
    ] {
        let mut body = serde_json::json!({
            "choices": [{"message": {"content": "ok"}}],
            "usage": {
                "prompt_tokens": 1_000_000,
                "completion_tokens": 500_000,
                "total_tokens": 1_500_000,
            }
        });
        if let Some(model) = reported_model {
            body["model"] = Value::from(model);
        }
        let response =
            parse_chat_completions_response(body.to_string().as_bytes(), REQUESTED, false)
                .expect("parsed response");
        let usage = attribute_byok_usage(&response, rates);
        assert_eq!(usage.requested_model, REQUESTED);
        assert_eq!(usage.observed_model, observed_model);
        assert_eq!(usage.usage.prompt_tokens, Some(1_000_000));
        assert_eq!(usage.usage.completion_tokens, Some(500_000));
        assert_eq!(usage.usage.total_tokens, Some(1_500_000));
        assert_eq!(usage.provider_reported_cost_usd, None);
        assert_eq!(usage.estimated_cost_usd, expected_cost);
        assert_eq!(usage.unpriced, expected_cost.is_none());
        token_sum += usage.usage.total_tokens.unwrap();
        unpriced_sum += usage.unpriced_tokens.unwrap();
    }
    assert_eq!(token_sum, 7_500_000);
    assert_eq!(unpriced_sum, 4_500_000);
}

#[test]
fn byok_provider_reported_cost_takes_precedence() {
    for cost in [0.0, 1.25] {
        let body = serde_json::json!({
            "model": "unmapped",
            "choices": [{"message": {"content": "ok"}}],
            "usage": {
                "prompt_tokens": 3,
                "completion_tokens": 2,
                "total_tokens": 0,
                "provider_reported_cost_usd": cost,
            }
        });
        let response =
            parse_chat_completions_response(body.to_string().as_bytes(), "alias", false)
                .expect("parsed response");
        let usage = attribute_byok_usage(&response, |_| panic!("rate lookup for billed usage"));
        assert_eq!(usage.observed_model, Some("unmapped"));
        assert_eq!(usage.usage.total_tokens, Some(0));
        assert_eq!(usage.provider_reported_cost_usd, Some(cost));
        assert_eq!(usage.estimated_cost_usd, None);
        assert!(!usage.unpriced);
        assert_eq!(usage.unpriced_tokens, Some(0));
    }
}

#[test]
fn openrouter_usage_cost_is_scoped_account_charge_and_invalid_values_stay_unknown() {
    for (cost, expected) in [
        (Some(serde_json::json!(0)), Some(0.0)),
        (Some(serde_json::json!(0.0000033)), Some(0.0000033)),
        (None, None),
        (Some(serde_json::json!("0.0000033")), None),
        (Some(serde_json::json!(-0.01)), None),
        (Some(serde_json::Value::Null), None),
    ] {
        let mut body = serde_json::json!({
            "model": "unmapped",
            "choices": [{"message": {"content": "ok"}}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1}
        });
        if let Some(cost) = cost {
            body["usage"]["cost"] = cost;
        }
        let response =
            parse_chat_completions_response(body.to_string().as_bytes(), "alias", true)
                .expect("parse OpenRouter response");
        let usage = attribute_byok_usage(&response, |_| Some([1.0, 1.0]));
        assert_eq!(usage.openrouter_account_charge_usd, expected);
        assert_eq!(usage.provider_reported_cost_usd, None);
        assert_eq!(usage.estimated_cost_usd, Some(0.000002));
        assert!(!usage.unpriced);
    }

    let non_finite = br#"{"model":"unmapped","choices":[{"message":{"content":"ok"}}],"usage":{"cost":1e400}}"#;
    let response = parse_chat_completions_response(non_finite, "alias", true)
        .expect("non-finite cost does not invalidate response");
    assert_eq!(response.openrouter_account_charge_usd, None);
}

#[test]
fn generic_endpoint_does_not_treat_usage_cost_as_provider_charge() {
    let body = serde_json::json!({
        "model": "unmapped",
        "choices": [{"message": {"content": "ok"}}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "cost": 0.0000033}
    });
    let response = parse_chat_completions_response(body.to_string().as_bytes(), "alias", false)
        .expect("parse generic response");
    let usage = attribute_byok_usage(&response, |_| Some([1.0, 1.0]));
    assert_eq!(usage.openrouter_account_charge_usd, None);
    assert_eq!(usage.provider_reported_cost_usd, None);
    assert_eq!(usage.estimated_cost_usd, Some(0.000002));
}

#[test]
fn payload_context_clamp_bounds_max_tokens_and_fails_closed_when_exhausted() {
    let target = NativeProviderTarget::BonsaiLocal {
        base_url: "http://127.0.0.1:8089".into(),
        model: DEFAULT_BONSAI_MODEL.to_owned(),
    };
    let policy = crate::context_policy::ContextPolicy {
        context_window_k_tokens: Some(8),
        ..crate::context_policy::ContextPolicy::default()
    };

    // 28_000 bytes -> 7_000 content tokens + 4 framing = 7_004 estimated tokens.
    let large_msg = "a".repeat(28_000);
    let mut req = NativeChatRequest::new(target.clone(), vec![ChatMessage::user(large_msg)]);
    assert_eq!(estimate_chat_messages_tokens(&req.messages), 7_004);

    // With max_tokens: None, payload omits max_tokens unchanged.
    let unclamped =
        build_chat_completions_payload_with_context_clamp(&req, &policy, 32_000, 96)
            .expect("None max_tokens should succeed");
    assert!(unclamped.get("max_tokens").is_none());

    // With max_tokens: Some(4096) and 8_000 window - 7_004 input - 96 margin = 900 remaining.
    req.max_tokens = Some(4096);
    let clamped = build_chat_completions_payload_with_context_clamp(&req, &policy, 32_000, 96)
        .expect("clamped payload should succeed");
    assert_eq!(clamped["max_tokens"], json!(900));

    // Plenty of headroom (model 32_000, default policy with no window override) keeps 4096.
    let default_policy = crate::context_policy::ContextPolicy::default();
    let roomy =
        build_chat_completions_payload_with_context_clamp(&req, &default_policy, 32_000, 96)
            .expect("roomy payload should succeed");
    assert_eq!(roomy["max_tokens"], json!(4096));

    // Window exhausted (7_004 + 996 = 8_000) fails closed with InvalidConfig.
    let err = build_chat_completions_payload_with_context_clamp(&req, &policy, 32_000, 996)
        .expect_err("exhausted window must fail closed");
    assert!(matches!(err, NativeHarnessError::InvalidConfig(_)));
}

#[test]
fn enable_thinking_sets_chat_template_kwargs_only_when_specified() {
    let target = NativeProviderTarget::qwen4_abliterated_local();
    let default_req = NativeChatRequest::new(target.clone(), vec![ChatMessage::user("hi")]);
    let default_payload =
        build_chat_completions_payload(&default_req).expect("default payload");
    assert!(default_payload.get("chat_template_kwargs").is_none());

    let fast_req = NativeChatRequest::new(target, vec![ChatMessage::user("hi")])
        .with_enable_thinking(false);
    let fast_payload = build_chat_completions_payload(&fast_req).expect("fast payload");
    assert_eq!(
        fast_payload["chat_template_kwargs"]["enable_thinking"],
        Value::Bool(false)
    );
}

#[test]
fn outbound_tools_are_sanitized_and_tool_call_args_round_trip() {
    let target = NativeProviderTarget::default();
    let mut req = NativeChatRequest::new(target, vec![ChatMessage::user("search")]);
    req.tools = vec![json!({
        "type": "function",
        "function": {
            "name": "query_records",
            "parameters": {
                "type": "object",
                "$defs": {
                    "Paging": {
                        "type": "object",
                        "properties": {
                            "page.size": { "type": "integer" }
                        }
                    }
                },
                "properties": {
                    "meta": { "type": "object" },
                    "filter.tag": { "type": "string" },
                    "paging": { "$ref": "#/$defs/Paging", "default": {} },
                    "include_archived": { "type": "boolean" }
                },
                "required": ["filter.tag"]
            }
        }
    })];

    let payload = build_chat_completions_payload(&req).expect("sanitized payload");
    let params = &payload["tools"][0]["function"]["parameters"];
    assert_eq!(
        params["properties"]["meta"],
        json!({ "type": "object", "properties": {}, "required": [] })
    );
    assert!(params["properties"].get("filter_tag").is_some());
    assert!(params["properties"].get("filter.tag").is_none());
    assert_eq!(params["required"], json!(["filter_tag"]));
    assert!(params["properties"]["paging"].get("default").is_none());

    let model_args = json!({
        "filter_tag": "urgent",
        "paging": "{\"page_size\": 25}",
        "include_archived": "true"
    });
    // The daemon only sends schemas; the MCP server is what coerces live tool calls.
    let normalized = fw_core::arg_coercion::coerce_tool_args(
        &req.tools[0]["function"]["parameters"],
        &model_args,
    );
    assert_eq!(normalized["filter.tag"], json!("urgent"));
    assert_eq!(normalized["paging"]["page.size"], json!(25));
    assert_eq!(normalized["include_archived"], json!(true));
}

#[test]
fn prefix_digest_and_patch_replay_track_sanitized_tool_schemas() {
    let adapter = Arc::new(PrefixAdapter::default());
    let runner = NativeHarnessRunner::new(adapter.clone(), Arc::new(EnvSecretProvider));
    let mut req = NativeChatRequest::new(
        NativeProviderTarget::default(),
        vec![
            ChatMessage::system("stable"),
            ChatMessage::user("first turn"),
        ],
    );
    req.prompt_window = Some("thread-sanitized-tools".into());
    req.tools = vec![json!({
        "type": "function",
        "function": {
            "name": "search_docs",
            "parameters": {
                "type": "object",
                "properties": {
                    "meta": { "type": "object" },
                    "filter.tag": { "type": "string" }
                },
                "required": ["filter.tag"]
            }
        }
    })];
    let send = |req: &NativeChatRequest| {
        runner.complete(req).unwrap();
        adapter.sent.lock().unwrap().clone()
    };

    // Enable prefix tracking with an empty initial receipt.
    *adapter.receipt.lock().unwrap() = Some(String::new());
    let first = send(&req);
    let expected_first_tool = json!({
        "type": "function",
        "function": {
            "name": "search_docs",
            "parameters": {
                "type": "object",
                "properties": {
                    "meta": { "type": "object", "properties": {}, "required": [] },
                    "filter_tag": { "type": "string" }
                },
                "required": ["filter_tag"]
            }
        }
    });
    assert_eq!(first["tools"], json!([expected_first_tool]));

    // Second turn with identical raw mutated tool produces a prefix cache hit (`tools: null`).
    req.messages[1] = ChatMessage::user("second turn");
    let second = send(&req);
    assert_eq!(second["fw_prefix"]["base"], first["fw_prefix"]["digest"]);
    assert_eq!(second["fw_prefix"]["tools"], Value::Null);
    assert!(second.get("tools").is_none());

    // Appending a second mutated tool emits a positional patch containing the sanitized tool.
    req.tools.push(json!({
        "type": "function",
        "function": {
            "name": "bare_tool",
            "parameters": { "type": "object" }
        }
    }));
    let patched = send(&req);
    let expected_second_tool = json!({
        "type": "function",
        "function": {
            "name": "bare_tool",
            "parameters": { "type": "object", "properties": {}, "required": [] }
        }
    });
    assert_eq!(
        patched["fw_prefix"]["tools"],
        json!([expected_second_tool, [0, 1]])
    );

    // Stale receipt forces full replay with both sanitized tools.
    *adapter.receipt.lock().unwrap() = Some("v1:stale".into());
    let replayed = send(&req);
    assert!(replayed["fw_prefix"].get("base").is_none());
    assert_eq!(
        replayed["tools"],
        json!([expected_second_tool, expected_first_tool])
    );
}
