use super::*;
use crate::model_catalog_routes::is_denied_model;
use crate::browser_url_policy::{EgressPolicy, UrlBlock};
pub(crate) use fw_core::custom_providers_state::UrlScheme;
use fw_core::custom_providers_state::ValidatedUrl;

pub(crate) fn parse_validated_url(raw: &str) -> Result<ValidatedUrl, &'static str> {
    let parsed = fw_core::custom_providers_state::parse_validated_url(raw)?;
    EgressPolicy::Endpoint
        .check_host_text(&parsed.host)
        .map_err(|block| match block {
            UrlBlock::Unparseable => "invalid_base_url",
            _ => "forbidden_url_host",
        })?;
    Ok(parsed)
}

use fw_core::custom_providers_state::{
    validate_api_key_env_syntax, validate_custom_provider_id_syntax, validate_display_name_syntax,
    validate_model_id_syntax,
};
use serde_json::Value;

/// Validate a custom provider identifier (`[a-z0-9][a-z0-9_-]{0,63}`).
pub fn validate_custom_provider_id(id: &str) -> Result<(), ProviderIngestError> {
    validate_custom_provider_id_syntax(id).map_err(ProviderIngestError::InvalidInput)
}

/// Validate a provider display name (1..=128 printable chars, never a raw secret).
pub fn validate_display_name(name: &str) -> Result<(), ProviderIngestError> {
    validate_display_name_syntax(name).map_err(ProviderIngestError::InvalidInput)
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

pub use fw_core::custom_providers_state::{CUSTOM_API_KEY_ENV_PREFIXES, has_custom_api_key_env_prefix};

pub(crate) fn validate_env_var_syntax(env_name: &str) -> Result<(), ProviderIngestError> {
    validate_api_key_env_syntax(env_name).map_err(ProviderIngestError::InvalidInput)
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
    validate_model_id_syntax(model).map_err(ProviderIngestError::InvalidInput)?;
    if is_denied_model(model.trim()) {
        return Err(ProviderIngestError::InvalidInput("forbidden_model"));
    }
    Ok(())
}

/// Recursively verify that a parsed JSON request payload contains no forbidden
/// credential field names (e.g. `api_key`, `secret`, `token`, `authorization`).
pub(super) fn reject_forbidden_secret_keys(value: &Value) -> Result<(), ProviderIngestError> {
    fw_core::custom_providers_state::reject_forbidden_secret_keys(value)
        .map_err(ProviderIngestError::InvalidInput)
}
