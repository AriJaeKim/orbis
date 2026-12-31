use super::MAX_REQUEST_MESSAGES_BYTES;
use super::error::NativeHarnessError;
use super::secrets::SecretValue;
use super::target::NativeProviderTarget;
use fw_core::schema_sanitizer::sanitize_openai_tool_schemas;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::fmt;

/// Chat message role in an OpenAI-compatible `/v1/chat/completions` request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatRole {
    System,
    User,
    Assistant,
}

/// Single chat message in a [`NativeChatRequest`].
///
/// Its [`fmt::Debug`] implementation omits `content` (prompts may contain pasted secrets).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    /// Set only after validating the persisted boundary. Never trust a wire marker.
    #[serde(skip)]
    pub(crate) verified_handoff: bool,
    /// Only audited automatic clears qualify for generated header handling.
    #[serde(skip)]
    pub(crate) generated_snapshot: bool,
    /// Pinned by persisted thread metadata, never by a request field.
    #[serde(skip)]
    pub(crate) pinned: bool,
    pub role: ChatRole,
    pub content: String,
}

impl fmt::Debug for ChatMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatMessage")
            .field("role", &self.role)
            .field("content_len", &self.content.len())
            .finish()
    }
}

impl ChatMessage {
    pub(crate) fn protected(&self) -> bool {
        self.pinned || self.verified_handoff || self.role == ChatRole::System
    }

    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::System,
            content: content.into(),
            pinned: false,
            verified_handoff: false,
            generated_snapshot: false,
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::User,
            content: content.into(),
            pinned: false,
            verified_handoff: false,
            generated_snapshot: false,
        }
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::Assistant,
            content: content.into(),
            pinned: false,
            verified_handoff: false,
            generated_snapshot: false,
        }
    }
}

/// Request passed to [`NativeHarnessRunner::complete`].
///
/// Its [`fmt::Debug`] implementation is metadata-only: no URL, env-var name, or message content.
#[derive(Clone, PartialEq)]
pub struct NativeChatRequest {
    pub target: NativeProviderTarget,
    pub messages: Vec<ChatMessage>,
    /// Stable thread identity including its reset/compaction generation.
    pub prompt_window: Option<String>,
    /// OpenAI-compatible tool declarations, sorted by name for transmission.
    pub tools: Vec<Value>,
    pub temperature: Option<f64>,
    pub max_tokens: Option<u32>,
    pub enable_thinking: Option<bool>,
    pub bearer_token: Option<SecretValue>,
}

impl fmt::Debug for NativeChatRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let content_bytes: usize = self.messages.iter().map(|m| m.content.len()).sum();
        f.debug_struct("NativeChatRequest")
            .field("target", &self.target)
            .field("messages_count", &self.messages.len())
            .field("messages_content_bytes", &content_bytes)
            .field("temperature", &self.temperature)
            .field("max_tokens", &self.max_tokens)
            .field("enable_thinking", &self.enable_thinking)
            .field("has_bearer_token", &self.bearer_token.is_some())
            .finish()
    }
}

impl NativeChatRequest {
    pub fn new(target: NativeProviderTarget, messages: Vec<ChatMessage>) -> Self {
        Self {
            target,
            messages,
            prompt_window: None,
            tools: Vec::new(),
            temperature: None,
            max_tokens: None,
            enable_thinking: None,
            bearer_token: None,
        }
    }

    pub fn with_temperature(mut self, temperature: f64) -> Self {
        self.temperature = Some(temperature);
        self
    }

    pub fn with_max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = Some(max_tokens);
        self
    }

    pub fn with_enable_thinking(mut self, enable_thinking: bool) -> Self {
        self.enable_thinking = Some(enable_thinking);
        self
    }

    pub fn with_bearer_token(mut self, token: SecretValue) -> Self {
        self.bearer_token = Some(token);
        self
    }
}

/// Reject empty or NUL-bearing messages, oversized content, and out-of-range sampling
/// parameters. Shared with the harness API so bad bodies fail before any slot or event.
pub(crate) fn validate_chat_request(request: &NativeChatRequest) -> Result<(), NativeHarnessError> {
    if request.messages.is_empty() {
        return Err(NativeHarnessError::InvalidConfig(
            "messages must contain at least one chat message".into(),
        ));
    }
    let mut total_bytes = 0usize;
    for tool in &request.tools {
        if !tool.is_object() {
            return Err(NativeHarnessError::InvalidConfig(
                "tool declaration must be an object".into(),
            ));
        }
        total_bytes = total_bytes.saturating_add(tool.to_string().len());
    }
    for msg in &request.messages {
        if msg.content.bytes().any(|b| b == 0) {
            return Err(NativeHarnessError::InvalidConfig(
                "message content must not contain NUL bytes".into(),
            ));
        }
        total_bytes = total_bytes.saturating_add(msg.content.len());
        if total_bytes > MAX_REQUEST_MESSAGES_BYTES {
            return Err(NativeHarnessError::InvalidConfig(format!(
                "combined message content exceeds maximum size ({MAX_REQUEST_MESSAGES_BYTES} bytes)"
            )));
        }
    }
    if let Some(temp) = request.temperature
        && (!temp.is_finite() || !(0.0..=2.0).contains(&temp))
    {
        return Err(NativeHarnessError::InvalidConfig(
            "temperature must be finite and within 0.0..=2.0".into(),
        ));
    }
    if let Some(max_tokens) = request.max_tokens
        && max_tokens == 0
    {
        return Err(NativeHarnessError::InvalidConfig(
            "max_tokens must be >= 1 when specified".into(),
        ));
    }
    Ok(())
}

fn tool_name(tool: &Value) -> &str {
    tool["function"]["name"]
        .as_str()
        .or_else(|| tool["name"].as_str())
        .unwrap_or_default()
}

/// Build the standard OpenAI-compatible `/v1/chat/completions` JSON request body
/// (`stream: false`).
pub fn build_chat_completions_payload(
    request: &NativeChatRequest,
) -> Result<Value, NativeHarnessError> {
    let mut obj = Map::new();
    obj.insert(
        "model".into(),
        Value::String(request.target.model().to_owned()),
    );
    obj.insert(
        "messages".into(),
        serde_json::to_value(&request.messages).map_err(|e| {
            NativeHarnessError::InvalidConfig(format!("failed to encode messages: {e}"))
        })?,
    );
    if !request.tools.is_empty() {
        let mut sanitized_tools = sanitize_openai_tool_schemas(&request.tools);
        // The runner fingerprints wire bytes, including nested object key order.
        for tool in &mut sanitized_tools {
            tool.sort_all_objects();
        }
        sanitized_tools.sort_unstable_by(|a, b| {
            tool_name(a)
                .cmp(tool_name(b))
                .then_with(|| a.to_string().cmp(&b.to_string()))
        });
        obj.insert("tools".into(), Value::Array(sanitized_tools));
    }
    // OpenAiApiKey also covers strict third-party APIs. Default validation
    // restricts this variant to the official HTTPS origin, even with BYOK overrides.
    if let Some(window) = request
        .prompt_window
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        && matches!(request.target, NativeProviderTarget::OpenAiApiKey { .. })
        && request
            .target
            .validate()
            .is_ok_and(|endpoint| endpoint.path() == "/v1/chat/completions")
    {
        let digest = format!("{:x}", Sha256::digest(window));
        obj.insert(
            "prompt_cache_key".into(),
            Value::String(digest[..32].into()),
        );
    }
    if let Some(temperature) = request.temperature {
        let num = serde_json::Number::from_f64(temperature).ok_or_else(|| {
            NativeHarnessError::InvalidConfig("temperature must be a finite JSON number".into())
        })?;
        obj.insert("temperature".into(), Value::Number(num));
    }
    if let Some(max_tokens) = request.max_tokens {
        obj.insert("max_tokens".into(), json!(max_tokens));
    }
    if let Some(enable_thinking) = request.enable_thinking {
        obj.insert(
            "chat_template_kwargs".into(),
            json!({ "enable_thinking": enable_thinking }),
        );
    }
    obj.insert("stream".into(), Value::Bool(false));
    Ok(Value::Object(obj))
}

/// Conservative token estimate for one chat message: `ceil(utf8_bytes / 4)` plus 4 for framing.
pub(crate) fn estimate_text_tokens(content: &str) -> u64 {
    (content.len() as u64).div_ceil(4).saturating_add(4)
}

/// Sum [`estimate_text_tokens`] over OpenAI-compatible chat messages, using saturating arithmetic.
pub fn estimate_chat_messages_tokens(messages: &[ChatMessage]) -> u64 {
    messages.iter().fold(0u64, |acc, msg| {
        acc.saturating_add(estimate_text_tokens(&msg.content))
    })
}

/// Build the `/v1/chat/completions` JSON request body with opt-in dynamic `max_tokens` clamping
/// against the remaining context window headroom.
///
/// When `request.max_tokens` is `Some(requested)`, clamps `max_tokens` via
/// [`crate::context_policy::clamp_max_output_tokens`] using `estimate_chat_messages_tokens` and
/// fails closed with [`NativeHarnessError::InvalidConfig`] if no output headroom remains.
/// When `request.max_tokens` is `None`, behaves identically to [`build_chat_completions_payload`].
pub fn build_chat_completions_payload_with_context_clamp(
    request: &NativeChatRequest,
    policy: &crate::context_policy::ContextPolicy,
    model_max_tokens: u64,
    safety_margin_tokens: u64,
) -> Result<Value, NativeHarnessError> {
    let mut payload = build_chat_completions_payload(request)?;
    if let Some(requested) = request.max_tokens {
        let tool_cost = payload
            .get("tools")
            .map_or(0, |tools| (tools.to_string().len() as u64).div_ceil(4));
        let estimated_input =
            estimate_chat_messages_tokens(&request.messages).saturating_add(tool_cost);
        let clamped = crate::context_policy::clamp_max_output_tokens(
            policy,
            requested,
            estimated_input,
            model_max_tokens,
            safety_margin_tokens,
        )
        .ok_or_else(|| {
            NativeHarnessError::InvalidConfig(
                "context window exhausted: no remaining headroom for max_tokens".into(),
            )
        })?;
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("max_tokens".into(), json!(clamped));
        }
    }
    Ok(payload)
}
