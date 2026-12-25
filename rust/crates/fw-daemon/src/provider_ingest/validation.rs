use super::*;
use crate::model_catalog_routes::is_denied_model;
use fw_core::secrets::{has_url_credentials, is_forbidden_secret_field, looks_like_raw_secret};
use serde_json::Value;
use std::net::{IpAddr, Ipv6Addr};

const MAX_URL_LEN: usize = 512;
const MAX_ID_LEN: usize = 64;
const MAX_DISPLAY_NAME_LEN: usize = 128;
const MAX_MODEL_ID_LEN: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UrlScheme {
    Http,
    Https,
}

impl UrlScheme {
    const fn default_port(self) -> u16 {
        match self {
            Self::Http => 80,
            Self::Https => 443,
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ValidatedUrl {
    pub(super) scheme: UrlScheme,
    pub(super) host: String,
    pub(super) port: u16,
    explicit_port: Option<u16>,
    bracketed_ipv6: bool,
    pub(super) path: String,
    pub(super) is_loopback: bool,
}

impl ValidatedUrl {
    pub(super) fn host_header(&self) -> String {
        let host = if self.bracketed_ipv6 {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        match self.explicit_port {
            Some(port) => format!("{host}:{port}"),
            None => host,
        }
    }

    fn canonical_base(&self) -> String {
        let trimmed_path = self.path.trim_end_matches('/');
        format!(
            "{}://{}{}",
            self.scheme.as_str(),
            self.host_header(),
            trimmed_path
        )
    }
}

fn is_valid_dns_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn is_forbidden_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_unspecified()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.octets()[0] == 0
        }
        IpAddr::V6(v6) => {
            let segs = v6.segments();
            let is_link_local = (segs[0] & 0xffc0) == 0xfe80;
            v6.is_unspecified() || v6.is_multicast() || is_link_local
        }
    }
}

fn validate_url_path(raw_path: &str) -> Result<(), &'static str> {
    if raw_path.contains('\\') {
        return Err("invalid_base_url");
    }
    let bytes = raw_path.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err("invalid_base_url");
            }
            let hex_str =
                std::str::from_utf8(&bytes[i + 1..i + 3]).map_err(|_| "invalid_base_url")?;
            let decoded = u8::from_str_radix(hex_str, 16).map_err(|_| "invalid_base_url")?;
            if matches!(decoded, b'.' | b'/' | b'\\' | b'%') || decoded < 0x20 || decoded == 0x7f {
                return Err("invalid_base_url");
            }
            i += 3;
            continue;
        }
        i += 1;
    }
    if raw_path
        .trim_end_matches('/')
        .split('/')
        .any(|seg| seg == "." || seg == "..")
    {
        return Err("invalid_base_url");
    }
    Ok(())
}

pub(super) fn parse_validated_url(raw: &str) -> Result<ValidatedUrl, &'static str> {
    if raw.is_empty()
        || raw.len() > MAX_URL_LEN
        || raw.contains('\\')
        || raw
            .chars()
            .any(|c| c.is_ascii_control() || c.is_whitespace())
    {
        return Err("invalid_base_url");
    }
    if raw.contains(['?', '#']) {
        return Err("invalid_base_url");
    }
    if has_url_credentials(raw) || looks_like_raw_secret(raw, false) {
        return Err("url_credentials_forbidden");
    }

    let (raw_scheme, rest) = raw.split_once("://").ok_or("invalid_url_scheme")?;
    let scheme = match raw_scheme.to_ascii_lowercase().as_str() {
        "http" => UrlScheme::Http,
        "https" => UrlScheme::Https,
        _ => return Err("invalid_url_scheme"),
    };

    let (authority, raw_path) = rest.find('/').map_or((rest, ""), |i| rest.split_at(i));
    if authority.is_empty() || authority.contains('@') {
        return Err("url_credentials_forbidden");
    }

    let (host, raw_port, bracketed_ipv6) = if let Some(after_open) = authority.strip_prefix('[') {
        let (v6_str, after_close) = after_open.split_once(']').ok_or("invalid_base_url")?;
        let parsed_v6 = v6_str.parse::<Ipv6Addr>().map_err(|_| "invalid_base_url")?;
        let port = if after_close.is_empty() {
            None
        } else {
            Some(after_close.strip_prefix(':').ok_or("invalid_base_url")?)
        };
        (parsed_v6.to_string(), port, true)
    } else {
        match authority.split_once(':') {
            Some((h, p)) => (h.to_ascii_lowercase(), Some(p), false),
            None => (authority.to_ascii_lowercase(), None, false),
        }
    };

    if host.is_empty() {
        return Err("invalid_base_url");
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_forbidden_ip(ip) {
            return Err("forbidden_url_host");
        }
    } else if host.len() > 253 || !host.split('.').all(is_valid_dns_label) {
        return Err("invalid_base_url");
    }

    let explicit_port = match raw_port {
        None => None,
        Some(p) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => {
            let parsed = p.parse::<u16>().map_err(|_| "invalid_base_url")?;
            if parsed == 0 {
                return Err("invalid_base_url");
            }
            Some(parsed)
        }
        Some(_) => return Err("invalid_base_url"),
    };
    let port = explicit_port.unwrap_or_else(|| scheme.default_port());
    let is_loopback = matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1");

    // Cleartext http:// is strictly limited to canonical loopback hosts.
    if scheme == UrlScheme::Http && !is_loopback {
        return Err("insecure_http_non_loopback");
    }

    validate_url_path(raw_path)?;
    let path = if raw_path.is_empty() {
        "/".to_owned()
    } else {
        raw_path.to_owned()
    };

    Ok(ValidatedUrl {
        scheme,
        host,
        port,
        explicit_port,
        bracketed_ipv6,
        path,
        is_loopback,
    })
}

/// Validate a custom provider identifier (`[a-z0-9][a-z0-9_-]{0,63}`).
pub fn validate_custom_provider_id(id: &str) -> Result<(), ProviderIngestError> {
    if !(1..=MAX_ID_LEN).contains(&id.len())
        || matches!(
            id,
            "schema_version" | "custom" | "ingest" | "auth" | "test" | "script" | "pacing-mode"
        )
        || !(id.as_bytes()[0].is_ascii_lowercase() || id.as_bytes()[0].is_ascii_digit())
        || !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
    {
        return Err(ProviderIngestError::InvalidInput("invalid_provider_id"));
    }
    Ok(())
}

/// Validate a provider display name (1..=128 printable chars, never a raw secret).
pub fn validate_display_name(name: &str) -> Result<(), ProviderIngestError> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_DISPLAY_NAME_LEN
        || trimmed.chars().any(char::is_control)
    {
        return Err(ProviderIngestError::InvalidInput("invalid_display_name"));
    }
    if looks_like_raw_secret(trimmed, false) || has_url_credentials(trimmed) {
        return Err(ProviderIngestError::InvalidInput("raw_secret_forbidden"));
    }
    Ok(())
}

/// Validate `base_url` against strict URL scheme and host rules for `kind`.
pub fn validate_provider_base_url(
    kind: CustomProviderKind,
    base_url: &str,
) -> Result<String, ProviderIngestError> {
    let trimmed = base_url.trim();
    if trimmed.is_empty() {
        if kind.requires_base_url() {
            return Err(ProviderIngestError::InvalidInput("missing_base_url"));
        }
        return Ok(String::new());
    }
    let parsed = parse_validated_url(trimmed).map_err(ProviderIngestError::InvalidInput)?;
    Ok(parsed.canonical_base())
}

/// Dedicated environment variable prefixes allowed for custom-provider API keys.
///
/// Enforcing an explicit namespace prevents custom providers from probing or
/// forwarding ambient daemon/system/provider credentials (e.g. `GITHUB_TOKEN`,
/// `ANTHROPIC_API_KEY`, `CLAUDE_CODE_OAUTH_TOKEN`, `OPENAI_API_KEY`, `GEMINI_API_KEY`).
pub const CUSTOM_API_KEY_ENV_PREFIXES: [&str; 2] =
    ["ORBIS_CUSTOM_PROVIDER_KEY_", "FW_CUSTOM_KEY_"];

/// Validate generic environment variable syntax (`[A-Z][A-Z0-9_]{1,127}`), rejecting raw secrets.
pub(crate) fn validate_env_var_syntax(env_name: &str) -> Result<(), ProviderIngestError> {
    if looks_like_raw_secret(env_name, true) {
        return Err(ProviderIngestError::InvalidInput("raw_secret_forbidden"));
    }
    let bytes = env_name.as_bytes();
    if !(2..=128).contains(&bytes.len())
        || !bytes[0].is_ascii_uppercase()
        || !bytes[1..]
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
    {
        return Err(ProviderIngestError::InvalidInput("invalid_api_key_env"));
    }
    Ok(())
}

/// Return `true` when `env_name` carries a dedicated custom-provider key prefix
/// followed by a non-empty alphanumeric suffix.
#[must_use]
pub fn has_custom_api_key_env_prefix(env_name: &str) -> bool {
    CUSTOM_API_KEY_ENV_PREFIXES.iter().any(|prefix| {
        env_name
            .strip_prefix(prefix)
            .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().any(|b| b.is_ascii_alphanumeric()))
    })
}

/// Validate a custom-provider API key environment variable name (`[A-Z][A-Z0-9_]{1,127}`),
/// rejecting raw secrets and requiring an explicit dedicated prefix
/// (`ORBIS_CUSTOM_PROVIDER_KEY_` or `FW_CUSTOM_KEY_`).
pub fn validate_api_key_env(env_name: &str) -> Result<(), ProviderIngestError> {
    validate_env_var_syntax(env_name)?;
    if !has_custom_api_key_env_prefix(env_name) {
        return Err(ProviderIngestError::InvalidInput("invalid_api_key_env"));
    }
    Ok(())
}

/// Validate a model identifier (printable ASCII, no whitespace/control/secrets/denylisted).
pub fn validate_model_id(model: &str) -> Result<(), ProviderIngestError> {
    let trimmed = model.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_MODEL_ID_LEN
        || trimmed
            .bytes()
            .any(|b| !b.is_ascii() || b.is_ascii_control() || b.is_ascii_whitespace())
        || trimmed.contains("..")
    {
        return Err(ProviderIngestError::InvalidInput("invalid_model_id"));
    }
    if looks_like_raw_secret(trimmed, false) {
        return Err(ProviderIngestError::InvalidInput("raw_secret_forbidden"));
    }
    if is_denied_model(trimmed) {
        return Err(ProviderIngestError::InvalidInput("forbidden_model"));
    }
    Ok(())
}

/// Recursively verify that a parsed JSON request payload contains no forbidden
/// credential field names (e.g. `api_key`, `secret`, `token`, `authorization`).
pub(super) fn reject_forbidden_secret_keys(value: &Value) -> Result<(), ProviderIngestError> {
    match value {
        Value::Object(map) => {
            for (key, val) in map {
                if is_forbidden_secret_field(key) {
                    return Err(ProviderIngestError::InvalidInput("raw_secret_forbidden"));
                }
                reject_forbidden_secret_keys(val)?;
            }
        }
        Value::Array(items) => {
            for item in items {
                reject_forbidden_secret_keys(item)?;
            }
        }
        _ => {}
    }
    Ok(())
}
