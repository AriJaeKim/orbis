//! Direct native OpenAI-compatible HTTP chat-completions harness for standalone
//! Fleet Watch execution.
//!
//! Supports local loopback inference servers (Bonsai `llama-server`, Ollama, LM Studio)
//! over a bounded `std::net::TcpStream` HTTP/1.1 transport and cloud BYOK API-key
//! providers (OpenAI/OpenRouter, Google Cloud Vertex/Gemini OpenAI-compatible endpoints)
//! through a pluggable [`ChatTransport`] trait — with zero external wrapper CLIs,
//! zero consumer OAuth scraping, and zero new crate dependencies.
//!
//! Security invariants:
//! - `#![forbid(unsafe_code)]`
//! - Cleartext `http://` is permitted strictly on loopback (`127.0.0.1`, `localhost`, `[::1]`).
//! - Local provider targets (`BonsaiLocal`, `OllamaLocal`) require loopback hosts.
//! - Cloud BYOK targets (`OpenAiApiKey`, `GeminiVertexByok`) require `https://`, bind to
//!   approved HTTPS origins (default official hosts or explicit operator-configured
//!   `allowed_origins`), unconditionally reject loopback/private/link-local hosts, require
//!   transports to forbid cross-origin redirects and validate resolved peer IP addresses, and
//!   resolve credentials solely via an explicit [`SecretProvider`] using an env-var name.
//! - Denylisted models are rejected.
//! - Secret material is wrapped in [`SecretValue`], never serialized, redacted in all
//!   `Debug`/`Display` output, and scrubbed from all error variants via
//!   [`sanitize_error_text`].
//! - HTTP responses are strictly bounded to `<= MAX_RESPONSE_BYTES` (2 MiB) fail-closed.
#![forbid(unsafe_code)]

pub(crate) mod hermes;
mod payload;
pub(crate) mod qwen;
mod response;
mod runner;

mod target;

/// Default loopback base URL for local Bonsai `llama-server`.
pub use fw_core::direct_cli_runner::DEFAULT_BONSAI_BASE_URL;
/// Default local Bonsai model identifier.
pub const DEFAULT_BONSAI_MODEL: &str = "bonsai-2.5-27b";
/// Default loopback base URL for local PC Qwen4-35B-A3B Abliterated `llama-server`.
pub const DEFAULT_QWEN4_ABLITERATED_BASE_URL: &str = "http://127.0.0.1:8096";
pub use crate::ports::models::{DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL, DEFAULT_QWEN4_LOCAL_MODEL};

/// Default Colab loopback Qwen4-35B-A3B Abliterated model identifier alias.
pub const DEFAULT_QWEN4_ABLITERATED_COLAB_MODEL: &str = "qwen4-35b-abliterated-ud-iq4-xs";
/// Colab loopback base URL for Qwen4-35B-A3B Abliterated (`a100`, port 8097).
pub const DEFAULT_QWEN4_ABLITERATED_COLAB_A100_BASE_URL: &str = "http://127.0.0.1:8097";
/// Colab loopback base URL for Qwen4-35B-A3B Abliterated (`l4`, port 8098).
pub const DEFAULT_QWEN4_ABLITERATED_COLAB_L4_BASE_URL: &str = "http://127.0.0.1:8098";
/// Colab loopback base URL for Qwen4-35B-A3B Abliterated (`t4`, port 8099).
pub const DEFAULT_QWEN4_ABLITERATED_COLAB_T4_BASE_URL: &str = "http://127.0.0.1:8099";
/// Colab loopback base URL for Qwen4-35B-A3B Abliterated (`h100`, port 8100).
pub const DEFAULT_QWEN4_ABLITERATED_COLAB_H100_BASE_URL: &str = "http://127.0.0.1:8100";
/// Colab loopback base URL for Qwen4-35B-A3B Abliterated (`g4`, port 8101).
pub const DEFAULT_QWEN4_ABLITERATED_COLAB_G4_BASE_URL: &str = "http://127.0.0.1:8101";
/// Default loopback base URL for local Ollama.
pub const DEFAULT_OLLAMA_BASE_URL: &str = "http://127.0.0.1:11434";

pub use crate::inference_transport::*;

pub use endpoint::{EndpointScheme, ValidatedEndpoint, is_globally_reachable_ip};
pub use error::{NativeHarnessError, sanitize_error_text};
pub use payload::{
    ChatMessage, ChatRole, NativeChatRequest, build_chat_completions_payload,
    build_chat_completions_payload_with_context_clamp, estimate_chat_messages_tokens,
};
pub(crate) use payload::{estimate_text_tokens, validate_chat_request};
pub use response::{
    ByokUsageAttribution, NativeChatResponse, NormalizedTokenUsage, attribute_byok_usage,
};
pub use runner::NativeHarnessRunner;
pub use secrets::{EnvSecretProvider, MapSecretProvider, SecretProvider, SecretValue};
pub use target::{NativeProviderTarget, is_forbidden_model};
pub use transport::{
    ChatTransport, ChatTransportRequest, ChatTransportResponse, LoopbackHttpConfig,
    LoopbackHttpTransport,
};

pub(crate) use http_wire::exchange_loopback_http;

#[cfg(test)]
pub(crate) mod tests;
