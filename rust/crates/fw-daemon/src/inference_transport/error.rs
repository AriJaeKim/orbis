use super::secrets::SecretValue;
use super::{MAX_RESPONSE_BYTES, MAX_RESPONSE_JSON_DEPTH};
use fw_core::{
    json::{Limits, parse_strict},
    secrets::{REDACTED, looks_like_raw_secret, redact_string},
};
use serde_json::Value;
use std::fmt;

/// Maximum UTF-8 bytes kept in a sanitized HTTP error snippet.
const MAX_ERROR_SNIPPET_BYTES: usize = 512;

/// Errors produced by [`NativeProviderTarget`] validation, [`ChatTransport`] calls,
/// or [`NativeHarnessRunner`] execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeHarnessError {
    /// Target URL, model, env-var name, or request parameters failed validation.
    InvalidConfig(String),
    /// Requested model is explicitly forbidden by policy.
    ForbiddenModel(String),
    /// Hermes refused a dispatch locally, before any upstream request.
    Denied { pacing: bool },
    /// Required API key was missing or empty in the configured [`SecretProvider`].
    MissingSecret { env_var: String },
    /// Transport cannot handle the target scheme or host (e.g., `https://` on loopback HTTP).
    UnsupportedTransport(String),
    /// Underlying network or I/O error (sanitized so no credentials leak).
    TransportIo(String),
    /// Remote or local server violated HTTP/1.1 framing rules.
    ProtocolError(String),
    /// HTTP response exceeded the configured byte cap (`<= 2 MiB`).
    ResponseTooLarge { limit: usize },
    /// Server returned a non-200 HTTP status; `message` is always secret-redacted.
    HttpStatus { status: u16, message: String },
    /// Server returned HTTP 200 with malformed or incomplete OpenAI chat JSON.
    InvalidResponse(String),
}

impl fmt::Display for NativeHarnessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(msg) => write!(f, "invalid native harness config: {msg}"),
            Self::ForbiddenModel(model) => write!(f, "model is forbidden by policy: {model}"),
            Self::Denied { .. } => f.write_str("Hermes admission denied"),
            Self::MissingSecret { env_var } => {
                write!(
                    f,
                    "required API key environment variable is unset or empty: {env_var}"
                )
            }
            Self::UnsupportedTransport(msg) => write!(f, "unsupported transport: {msg}"),
            Self::TransportIo(msg) => write!(f, "transport I/O error: {msg}"),
            Self::ProtocolError(msg) => write!(f, "HTTP protocol error: {msg}"),
            Self::ResponseTooLarge { limit } => {
                write!(
                    f,
                    "HTTP response exceeded maximum size limit ({limit} bytes)"
                )
            }
            Self::HttpStatus { status, message } => {
                write!(f, "provider returned HTTP {status}: {message}")
            }
            Self::InvalidResponse(msg) => write!(f, "invalid chat completions response: {msg}"),
        }
    }
}

impl std::error::Error for NativeHarnessError {}

impl NativeHarnessError {
    /// Only connect_candidates_with_deadline emits this prefix, before any request bytes.
    pub(crate) fn connect_failed(&self) -> bool {
        matches!(self, Self::TransportIo(msg) if msg.starts_with("failed to connect to "))
    }
}

const MAX_ERROR_IDENTIFIER_BYTES: usize = 64;

fn is_safe_error_identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_ERROR_IDENTIFIER_BYTES
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/'))
        && !looks_like_raw_secret(s, false)
}

fn extract_safe_error_code(val: &Value) -> Option<String> {
    match val {
        Value::String(s) if is_safe_error_identifier(s) => Some(s.clone()),
        Value::Number(n) => n
            .as_u64()
            .map(|v| v.to_string())
            .or_else(|| n.as_i64().map(|v| v.to_string())),
        _ => None,
    }
}

pub(crate) fn extract_http_error_summary(status: u16, body: &[u8]) -> String {
    if let Ok(Value::Object(root)) = parse_strict(
        body,
        Limits {
            max_bytes: MAX_RESPONSE_BYTES,
            max_depth: MAX_RESPONSE_JSON_DEPTH,
        },
    ) && let Some(err_obj) = root.get("error").and_then(Value::as_object)
    {
        let err_type = err_obj
            .get("type")
            .and_then(Value::as_str)
            .filter(|s| is_safe_error_identifier(s));
        let err_code = err_obj.get("code").and_then(extract_safe_error_code);

        match (err_type, err_code) {
            (Some(ty), Some(code)) => return format!("error.type={ty}, error.code={code}"),
            (Some(ty), None) => return format!("error.type={ty}"),
            (None, Some(code)) => return format!("error.code={code}"),
            (None, None) => {}
        }
    }
    format!("upstream HTTP {status} (body omitted)")
}

use crate::ports::redaction::redact_inline_auth_schemes;
/// Sanitize an untrusted error string so neither the active secret nor any known
/// credential pattern can ever appear in returned errors or logs.
pub fn sanitize_error_text(raw: &str, active_secret: Option<&SecretValue>) -> String {
    let mut text = raw.to_owned();
    if let Some(secret) = active_secret {
        let needle = secret.expose();
        if !needle.is_empty() {
            text = text.replace(needle, REDACTED);
        }
    }
    text = redact_inline_auth_schemes(&text);
    text = redact_string(&text);

    // Strip control chars (except spaces) and bound length safely on a UTF-8 boundary.
    let cleaned: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.len() <= MAX_ERROR_SNIPPET_BYTES {
        trimmed.to_owned()
    } else {
        let mut end = MAX_ERROR_SNIPPET_BYTES;
        while end > 0 && !trimmed.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &trimmed[..end])
    }
}

pub(crate) fn sanitize_error(
    err: NativeHarnessError,
    active_secret: Option<&SecretValue>,
) -> NativeHarnessError {
    match err {
        NativeHarnessError::Denied { .. } => err,
        NativeHarnessError::InvalidConfig(msg) => {
            NativeHarnessError::InvalidConfig(sanitize_error_text(&msg, active_secret))
        }
        NativeHarnessError::ForbiddenModel(model) => {
            NativeHarnessError::ForbiddenModel(sanitize_error_text(&model, active_secret))
        }
        NativeHarnessError::MissingSecret { env_var } => NativeHarnessError::MissingSecret {
            env_var: sanitize_error_text(&env_var, active_secret),
        },
        NativeHarnessError::UnsupportedTransport(msg) => {
            NativeHarnessError::UnsupportedTransport(sanitize_error_text(&msg, active_secret))
        }
        NativeHarnessError::TransportIo(msg) => {
            NativeHarnessError::TransportIo(sanitize_error_text(&msg, active_secret))
        }
        NativeHarnessError::ProtocolError(msg) => {
            NativeHarnessError::ProtocolError(sanitize_error_text(&msg, active_secret))
        }
        NativeHarnessError::ResponseTooLarge { limit } => {
            NativeHarnessError::ResponseTooLarge { limit }
        }
        NativeHarnessError::HttpStatus { status, message } => NativeHarnessError::HttpStatus {
            status,
            message: sanitize_error_text(&message, active_secret),
        },
        NativeHarnessError::InvalidResponse(msg) => {
            NativeHarnessError::InvalidResponse(sanitize_error_text(&msg, active_secret))
        }
    }
}
