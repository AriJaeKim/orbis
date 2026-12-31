use super::*;

/// Validate a provider identifier (`[a-z0-9_-]{1,64}`, starting with `[a-z0-9]`).
pub fn validate_provider_id(id: &str) -> Result<(), ProviderEvalError> {
    if !(1..=MAX_PROVIDER_LEN).contains(&id.len())
        || !(id.as_bytes()[0].is_ascii_lowercase() || id.as_bytes()[0].is_ascii_digit())
        || !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
    {
        return Err(ProviderEvalError::InvalidInput("invalid_provider_id"));
    }
    if looks_like_raw_secret(id, false) {
        return Err(ProviderEvalError::InvalidInput("raw_secret_forbidden"));
    }
    Ok(())
}

/// Validate a model identifier's format, length, and secret hygiene (without denylist check).
///
/// Used when loading persisted capability profiles so adding a model to the denylist does not
/// brick existing stores with `503`.
pub fn validate_model_id_format(model: &str) -> Result<(), ProviderEvalError> {
    let trimmed = model.trim();
    if trimmed.is_empty()
        || trimmed != model
        || trimmed.len() > MAX_MODEL_LEN
        || trimmed
            .bytes()
            .any(|b| !b.is_ascii() || b.is_ascii_control() || b.is_ascii_whitespace())
        || trimmed.contains("..")
        || trimmed.contains(PROFILE_KEY_SEPARATOR)
    {
        return Err(ProviderEvalError::InvalidInput("invalid_model_id"));
    }
    if looks_like_raw_secret(trimmed, false) {
        return Err(ProviderEvalError::InvalidInput("raw_secret_forbidden"));
    }
    Ok(())
}

/// Validate a model identifier for API requests (printable ASCII, no whitespace/control/`..`/`::`, not denylisted).
pub fn validate_model_id(model: &str) -> Result<(), ProviderEvalError> {
    validate_model_id_format(model)?;
    if is_denied_model(model) {
        return Err(ProviderEvalError::InvalidInput("forbidden_model"));
    }
    Ok(())
}

pub(super) fn validate_category(category: &str) -> Result<(), ProviderEvalError> {
    if category.is_empty()
        || category.len() > MAX_CATEGORY_LEN
        || category.chars().any(char::is_control)
        || category.contains("..")
    {
        return Err(ProviderEvalError::InvalidInput("invalid_category"));
    }
    if looks_like_raw_secret(category, false) {
        return Err(ProviderEvalError::InvalidInput("raw_secret_forbidden"));
    }
    Ok(())
}
