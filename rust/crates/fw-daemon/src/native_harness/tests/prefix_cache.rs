use super::*;

const OPENAI: &str = "https://api.openai.com/v1";
const ROUTER: &str = "https://openrouter.ai/api/v1";
const SONNET: &str = "anthropic/claude-sonnet-4.6";

fn request(url: &str, model: &str) -> NativeChatRequest {
    let target = NativeProviderTarget::OpenAiApiKey {
        base_url: url.into(),
        model: model.into(),
        api_key_env: "TEST_SLOT".into(),
    };
    let mut req = NativeChatRequest::new(
        target,
        vec![
            ChatMessage::system("static rules\n".repeat(330)),
            ChatMessage::system("project context"),
            ChatMessage::assistant("session summary"),
            ChatMessage::user("live cues"),
        ],
    );
    req.prompt_window = Some("private-window".into());
    req.tools = vec![
        json!({"type":"function","function":{"name":"z"}}),
        json!({"type":"function","function":{"name":"a","parameters":{"type":"object"}}}),
    ];
    req
}

fn payload(req: &NativeChatRequest) -> Value {
    build_chat_completions_payload(req).unwrap()
}

#[test]
fn scoped_key_binds_identity_model_rules_project_and_sanitized_tools() {
    let req = request(OPENAI, "gpt-4.1-mini");
    let first = payload(&req);
    let key = first["prompt_cache_key"].as_str().unwrap();
    assert!(!first.to_string().contains("TEST_SLOT"));
    assert!(!first.to_string().contains("private-window"));
    let mut next = req.clone();
    next.tools.reverse();
    next.messages[2].content.push_str(" updated");
    next.messages[3].content.push_str(" time=123");
    assert_eq!(payload(&next)["prompt_cache_key"], key);
    for change in 0..6 {
        let mut next = req.clone();
        let NativeProviderTarget::OpenAiApiKey {
            model, api_key_env, ..
        } = &mut next.target
        else {
            unreachable!()
        };
        match change {
            0 => *model = "gpt-4.1".into(),
            1 => *api_key_env = "OTHER_SLOT".into(),
            2 => next.prompt_window = Some("another-window".into()),
            3 => next.messages[0].content.push_str("new rule"),
            4 => next.messages[1].content.push_str("new repo"),
            _ => {
                next.tools[1]["function"]["parameters"]["properties"] =
                    json!({"limit":{"type":"integer"}})
            }
        }
        let body = payload(&next);
        assert_ne!(
            body["prompt_cache_key"].as_str().unwrap(),
            key,
            "case {change}"
        );
    }
}

#[test]
fn unsupported_or_short_prefixes_never_send_cache_fields() {
    for (url, model) in [
        (OPENAI, "gpt-4.1-unknown"),
        (OPENAI, SONNET),
        (ROUTER, "anthropic/claude-future"),
        (ROUTER, "openai/gpt-4.1"),
        (ROUTER, "anthropic/claude-opus-4.6"),
        ("https://openrouter.ai.example.org/api/v1", SONNET),
        ("https://openrouter.ai/other", SONNET),
        ("https://api.anthropic.com/v1", "claude-sonnet-4-6"),
        ("https://third.party/v1", "gpt-4.1"),
    ] {
        let mut req = request(url, model);
        req.tools[0]["cache_control"] = json!({"type":"ephemeral"});
        req.tools[1]["function"]["cache_control"] = json!({"type":"ephemeral"});
        let body = payload(&req);
        assert!(body.get("prompt_cache_key").is_none());
        assert!(!body.to_string().contains("cache_control"), "{url} {model}");
    }
    for (url, model) in [(OPENAI, "gpt-4.1"), (ROUTER, SONNET)] {
        let mut req = request(url, model);
        req.tools.clear();
        req.messages = vec![
            ChatMessage::system("a".repeat(4092)),
            ChatMessage::user("x".repeat(10000)),
        ];
        assert!(!payload(&req).to_string().contains("cache"));
        req.messages[0].content.push_str("abcd");
        assert!(payload(&req).to_string().contains("cache"));
    }
}

#[test]
fn tools_only_breakpoint_never_includes_history_or_a_later_system_turn() {
    let mut req = request(ROUTER, SONNET);
    req.messages = vec![
        ChatMessage::user("previous question"),
        ChatMessage::system("late system turn"),
        ChatMessage::assistant("answer"),
        ChatMessage::user("new turn"),
    ];
    req.tools[0]["function"]["description"] = json!("tool description ".repeat(200));
    let first = payload(&req);
    assert_eq!(first["messages"], json!(req.messages));
    assert_eq!(first["tools"][1]["function"]["name"], "z");
    assert_eq!(
        first["tools"][1]["cache_control"],
        json!({"type":"ephemeral","ttl":"1h"})
    );
    assert_eq!(first.to_string().matches("cache_control").count(), 1);
    req.tools.reverse();
    assert_eq!(payload(&req).to_string(), first.to_string());
}

#[derive(Default)]
struct Capture(Mutex<Vec<u8>>);
impl ChatTransport for Capture {
    fn forbids_cross_origin_redirects(&self) -> bool {
        true
    }
    fn validates_resolved_peer_addresses(&self) -> bool {
        true
    }
    fn post_chat_completions(
        &self,
        req: &ChatTransportRequest,
    ) -> Result<ChatTransportResponse, NativeHarnessError> {
        self.0.lock().unwrap().clone_from(&req.body_json);
        Ok(ChatTransportResponse {
            status: 200,
            body: br#"{"choices":[{"message":{"role":"assistant","content":"ok"}}]}"#.to_vec(),
        })
    }
}

#[test]
fn runner_sends_one_stable_breakpoint_and_keeps_roles_and_live_cues() {
    let capture = Arc::new(Capture::default());
    let slots = MapSecretProvider::new()
        .with_secret("TEST_SLOT", "synthetic-test-value")
        .unwrap();
    let runner = NativeHarnessRunner::new(capture.clone(), Arc::new(slots))
        .with_allowed_origins(["https://openrouter.ai", "https://api.openai.com"]);
    for (url, model) in [(ROUTER, SONNET), (OPENAI, "gpt-4.1-mini")] {
        let mut req = request(url, model);
        let mut baseline = None;
        for turn in 0..100 {
            req.tools.reverse();
            req.messages[3] = ChatMessage::user(format!("time={turn} meter={turn}\n"));
            runner.complete(&req).unwrap();
            let body: Value = serde_json::from_slice(&capture.0.lock().unwrap()).unwrap();
            assert_eq!(body["tools"][0]["function"]["name"], "a");
            let messages = body["messages"].as_array().unwrap();
            assert_eq!(messages.len(), 4);
            assert_eq!(messages[0]["content"], req.messages[0].content);
            assert_eq!(messages[2]["role"], "assistant");
            assert_eq!(messages[3]["content"], req.messages[3].content);
            let stable =
                serde_json::to_vec(&(&messages[..2], &body["tools"], &body["prompt_cache_key"]))
                    .unwrap();
            assert_eq!(baseline.get_or_insert_with(|| stable.clone()), &stable);
            if url == ROUTER {
                assert!(body.get("prompt_cache_key").is_none());
                assert_eq!(body.to_string().matches("cache_control").count(), 1);
                assert_eq!(
                    messages[1]["content"],
                    json!([{
                        "type":"text","text":"project context","cache_control":{"type":"ephemeral","ttl":"1h"}
                    }])
                );
            } else {
                assert!(body["prompt_cache_key"].is_string());
                assert!(!body.to_string().contains("cache_control"));
            }
        }
    }
}
