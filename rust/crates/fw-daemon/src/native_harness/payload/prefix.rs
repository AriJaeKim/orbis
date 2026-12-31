//! Provider-aware caching for the native Chat Completions wire format.
use super::{ChatRole, NativeChatRequest, NativeHarnessError, NativeProviderTarget};
use fw_core::prompt_compiler::{
    ChatBands, CompiledChat, PromptCompiler,
    canonical::{ContentClass, estimate_tokens},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const MIN_PREFIX_TOKENS: u32 = 1_024;
const OPENROUTER: &str = "https://openrouter.ai";

pub(super) fn compile(
    request: &NativeChatRequest,
    tools: Vec<Value>,
) -> Result<CompiledChat, NativeHarnessError> {
    // Only leading system messages are reusable. Do not promote system turns
    // embedded in history. The harness attaches live cues to the final user turn.
    let count = request
        .messages
        .iter()
        .take_while(|m| m.role == ChatRole::System)
        .count();
    let (prefix, conversation) = request.messages.split_at(count);
    // The frozen envelope can already include the entire system block. Keep
    // such blocks indivisible, including their whitespace and message boundaries.
    let static_count = usize::from(
        prefix
            .first()
            .is_some_and(|m| !crate::frozen_context::reserved(&m.content)),
    );
    let (system, project) = prefix.split_at(static_count);
    let turn_count = usize::from(
        conversation
            .last()
            .is_some_and(|m| m.role == ChatRole::User),
    );
    let (session, turn) = conversation.split_at(conversation.len() - turn_count);
    PromptCompiler::compile_chat(ChatBands {
        system,
        tools,
        project,
        session,
        turn,
    })
    .map_err(|e| NativeHarnessError::InvalidConfig(format!("failed to encode messages: {e}")))
}

enum Cache {
    OpenAi,
    Claude { minimum_tokens: u32 },
}

fn capability(target: &NativeProviderTarget) -> Option<Cache> {
    let NativeProviderTarget::OpenAiApiKey { model, .. } = target else {
        return None;
    };
    // Match the entire canonical route. This does not authorize a send. The
    // runner separately validates against the operator's actual allowlist.
    let endpoint = target
        .validate_with_allowed_origins(&["https://api.openai.com".into(), OPENROUTER.into()])
        .ok()?;
    match (endpoint.origin().as_str(), endpoint.path()) {
        ("https://api.openai.com", "/v1/chat/completions") => match model.as_str() {
            "gpt-4o" | "gpt-4o-mini" | "gpt-4.1" | "gpt-4.1-mini" | "gpt-4.1-nano" | "o3"
            | "o3-mini" | "o4-mini" | "gpt-5" | "gpt-5-mini" | "gpt-5-nano" | "gpt-5.1"
            | "gpt-5.2" | "gpt-5.4" | "gpt-5.4-mini" | "gpt-5.4-nano" | "gpt-5.5" | "gpt-5.6"
            | "gpt-6.3-astra" | "gpt-6.2-astra" | "gpt-6.2-sol" | "gpt-6.1-terra"
            | "gpt-6-luna" => Some(Cache::OpenAi),
            _ => None,
        },
        // Anthropic's own OpenAI compatibility layer does not implement
        // prompt caching. OpenRouter supports explicit 1h content breakpoints.
        (OPENROUTER, concat!("/", "api/v1/chat/completions")) => {
            let minimum_tokens = match model.strip_prefix("anthropic/claude-")? {
                "opus-4.5" | "opus-4.6" | "haiku-4.5" => 4_096,
                "opus-4.7" | "3.5-haiku" => 2_048,
                "sonnet-4" | "sonnet-4.5" | "sonnet-4.6" | "opus-4" | "opus-4.1" | "opus-4.8"
                | "opus-5" | "opus-5.5" | "opus-5.6" | "sonnet-5" | "sonnet-5.5" | "sonnet-5.6"
                | "haiku-5.5" | "fable-5" | "fable-5.1" | "fable-5.2" => MIN_PREFIX_TOKENS,
                _ => return None,
            };
            Some(Cache::Claude { minimum_tokens })
        }
        _ => None,
    }
}

pub(super) fn apply_cache(request: &NativeChatRequest, chat: &mut CompiledChat) -> Option<String> {
    let cache = capability(&request.target)?;
    let prefix = &mut chat.messages[..chat.prefix_messages];
    let mut tokens = 0u32;
    if !chat.tools.is_empty() {
        tokens = estimate_tokens(
            &serde_json::to_string(&chat.tools).ok()?,
            ContentClass::JsonSchema,
        );
    }
    for message in prefix.iter() {
        tokens = tokens.saturating_add(estimate_tokens(
            message["content"].as_str()?,
            ContentClass::Prose,
        ));
    }
    match cache {
        Cache::OpenAi if tokens >= MIN_PREFIX_TOKENS => {
            let scope = request
                .prompt_window
                .as_deref()
                .filter(|s| !s.trim().is_empty())?;
            // JSON framing distinguishes adjacent fields and message boundaries.
            // Identity is the configured key slot, never the bearer value.
            let bytes = serde_json::to_vec(&(
                scope,
                request.target.api_key_env()?,
                request.target.model(),
                prefix,
                &chat.tools,
            ))
            .ok()?;
            let digest = format!("{:x}", Sha256::digest(bytes));
            Some(format!("orbis:v1:{}", &digest[..32]))
        }
        Cache::Claude { minimum_tokens } if tokens >= minimum_tokens => {
            // Tools precede system blocks in Claude's cache. One breakpoint
            // covers both without including any session history or live cues.
            let control = json!({"type": "ephemeral", "ttl": "1h"});
            if let Some(message) = prefix.last_mut() {
                let text = message["content"].take();
                message["content"] = json!([{"type":"text", "text":text, "cache_control":control}]);
            } else if let Some(tool) = chat.tools.last_mut().and_then(Value::as_object_mut) {
                tool.insert("cache_control".into(), control);
            }
            None
        }
        _ => None,
    }
}
