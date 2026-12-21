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

use std::time::Duration;

mod endpoint;
mod error;
mod http_wire;
mod payload;
pub(crate) mod qwen;
mod response;
mod runner;
mod secrets;
mod target;
mod transport;

/// Default loopback base URL for local Bonsai `llama-server`.
pub use fw_core::direct_cli_runner::DEFAULT_BONSAI_BASE_URL;
/// Default local Bonsai model identifier.
pub const DEFAULT_BONSAI_MODEL: &str = "bonsai-2.5-27b";
/// Default loopback base URL for local PC Qwen4-35B-A3B Abliterated `llama-server`.
pub const DEFAULT_QWEN4_ABLITERATED_BASE_URL: &str = "http://127.0.0.1:8096";
/// Aligned model alias for Orbis local prompt and delegate dispatch.
pub const DEFAULT_QWEN4_LOCAL_MODEL: &str = "qwen4-35b-a3b";
/// Explicit model identifier used by the Web UI Local catalog and Qwen shortcut.
pub const DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL: &str = "qwen4-35b-abliterated-ud-iq4_xs";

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

/// Hard upper bound on any HTTP response body read from a provider (2 MiB).
pub const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
/// Hard upper bound on HTTP response header block bytes (32 KiB).
pub const MAX_RESPONSE_HEADER_BYTES: usize = 32 * 1024;
/// Hard upper bound on HTTP response header count.
pub const MAX_RESPONSE_HEADERS: usize = 128;
/// Hard upper bound on combined message content bytes in one request (1 MiB).
pub const MAX_REQUEST_MESSAGES_BYTES: usize = 1024 * 1024;
/// Maximum JSON nesting depth for provider responses.
const MAX_RESPONSE_JSON_DEPTH: usize = 64;

/// Default TCP connect timeout for [`LoopbackHttpTransport`].
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Default TCP write timeout for [`LoopbackHttpTransport`].
pub const DEFAULT_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// Default TCP read timeout (and total response read deadline) for [`LoopbackHttpTransport`].
pub const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(60);
/// Default absolute end-to-end deadline [`NativeHarnessRunner`] passes to every
/// [`ChatTransport`] call (the sum of the default connect, write, and read phase budgets).
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(
    DEFAULT_CONNECT_TIMEOUT.as_secs()
        + DEFAULT_WRITE_TIMEOUT.as_secs()
        + DEFAULT_READ_TIMEOUT.as_secs(),
);

pub use endpoint::{EndpointScheme, ValidatedEndpoint, is_globally_reachable_ip};
pub use error::{NativeHarnessError, sanitize_error_text};
pub(crate) use error::redact_inline_auth_schemes;
pub use payload::{
    ChatMessage, ChatRole, NativeChatRequest, build_chat_completions_payload,
    build_chat_completions_payload_with_context_clamp, estimate_chat_messages_tokens,
    normalize_tool_call_arguments,
};
pub(crate) use payload::validate_chat_request;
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
pub(crate) use transport::read_loopback_health;
pub(crate) use http_wire::exchange_loopback_http;

#[cfg(test)]
pub(crate) mod tests;
