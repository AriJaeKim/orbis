//! Field-level validators for provider registry schema v1.

use std::collections::HashSet;
use std::net::IpAddr;

use caseless::default_case_fold_str;
use fw_core::secrets::looks_like_raw_secret;
use serde_json::Value;
use url::Url;

use crate::json_strict::finite_f64;
use crate::json_strict::strict_i64;

use super::{
    has_control_chars, push_err, regexes, safe_field_label, AuthMode, ProviderCapsV1,
    ValidationErrorV1, MAX_LABEL_CHARS, MAX_MODELS, MAX_MONTHLY_USD, MAX_URL_CHARS,
    PROVIDERS_SCHEMA_VERSION,
};

pub(super) fn validate_schema_version(val: &Value, path: &str, errors: &mut Vec<ValidationErrorV1>) -> u32 {
    if strict_i64(val) != Some(PROVIDERS_SCHEMA_VERSION as i64) {
        let field = path.rsplit('.').next().unwrap_or(path);
        push_err(
            errors,
            "unsupported_schema_version",
            path,
            format!("{field} must be integer {PROVIDERS_SCHEMA_VERSION}"),
        );
    }
    PROVIDERS_SCHEMA_VERSION
}

pub(super) fn validate_display_name(
    raw: Option<&Value>,
    path: &str,
    errors: &mut Vec<ValidationErrorV1>,
) -> Option<String> {
    let val = raw?;
    if val.is_null() {
        return None;
    }
    let Some(s) = val.as_str() else {
        push_err(errors, "invalid_display_name", path, "display_name must be a string or null");
        return None;
    };
    if looks_like_raw_secret(s, false) {
        push_err(
            errors,
            "embedded_secret",
            path,
            "raw secret or credential material is forbidden in display_name",
        );
        return None;
    }
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_LABEL_CHARS || has_control_chars(trimmed) {
        push_err(
            errors,
            "invalid_display_name",
            path,
            format!("display_name must be 1..={MAX_LABEL_CHARS} single-line characters"),
        );
        return None;
    }
    Some(trimmed.to_owned())
}

pub(super) fn validate_base_url(
    raw: Option<&Value>,
    auth_mode: Option<AuthMode>,
    path: &str,
    errors: &mut Vec<ValidationErrorV1>,
) -> Option<String> {
    let val = match raw {
        None | Some(Value::Null) => {
            if auth_mode == Some(AuthMode::Local) {
                push_err(errors, "missing_base_url", path, "local providers require a loopback base_url");
            }
            return None;
        }
        Some(v) => v,
    };
    let Some(s) = val.as_str() else {
        push_err(errors, "invalid_base_url", path, "base_url must be a string or null");
        return None;
    };
    if looks_like_raw_secret(s, false) {
        push_err(
            errors,
            "embedded_secret",
            path,
            "raw secret or credential material is forbidden in base_url",
        );
        return None;
    }
    if s.is_empty()
        || s.len() > MAX_URL_CHARS
        || has_control_chars(s)
        || s.chars().any(char::is_whitespace)
        || s.contains('\\')
    {
        push_err(
            errors,
            "invalid_base_url",
            path,
            "base_url must be a non-empty URL without whitespace, backslashes, or control chars",
        );
        return None;
    }
    if s.contains('?') || s.contains('#') {
        push_err(
            errors,
            "invalid_base_url",
            path,
            "base_url must not include a query string or fragment",
        );
        return None;
    }
    let parsed = match Url::parse(s) {
        Ok(u) => u,
        Err(_) => {
            push_err(errors, "invalid_base_url", path, "base_url is not a valid URL");
            return None;
        }
    };
    if !parsed.username().is_empty() || parsed.password().is_some() || s.contains('@') {
        push_err(errors, "embedded_secret", path, "credentials are forbidden in base_url");
        return None;
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        push_err(
            errors,
            "invalid_base_url",
            path,
            "base_url must not include a query string or fragment",
        );
        return None;
    }
    let scheme = parsed.scheme().to_ascii_lowercase();
    let Some(host_str) = parsed.host_str() else {
        push_err(errors, "invalid_base_url", path, "base_url must include a valid host");
        return None;
    };
    let host_unbracketed = host_str
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    let is_ip = match host_unbracketed.parse::<IpAddr>() {
        Ok(addr) => {
            if addr.is_unspecified() {
                push_err(
                    errors,
                    "invalid_base_url",
                    path,
                    "base_url must not use an unspecified bind address",
                );
                return None;
            }
            true
        }
        Err(_) => {
            if host_unbracketed.len() > 253 || !regexes().dns_host.is_match(&host_unbracketed) {
                push_err(errors, "invalid_base_url", path, "base_url contains an invalid host");
                return None;
            }
            false
        }
    };

    if let Some(port) = parsed.port() {
        if port == 0 {
            push_err(errors, "invalid_base_url", path, "base_url port must be between 1 and 65535");
            return None;
        }
    }

    match auth_mode {
        Some(AuthMode::Local) => {
            let local_host = matches!(host_unbracketed.as_str(), "127.0.0.1" | "localhost" | "::1");
            if !matches!(scheme.as_str(), "http" | "https") || !local_host {
                push_err(
                    errors,
                    "invalid_base_url",
                    path,
                    "local base_url must use http:// or https:// on 127.0.0.1, localhost, or [::1]",
                );
                return None;
            }
        }
        Some(AuthMode::Subscription | AuthMode::ApiKey) => {
            if scheme != "https" {
                push_err(
                    errors,
                    "invalid_base_url",
                    path,
                    "remote provider base_url must use https://",
                );
                return None;
            }
        }
        None => {
            if !matches!(scheme.as_str(), "http" | "https") {
                push_err(
                    errors,
                    "invalid_base_url",
                    path,
                    "base_url must use https:// (or http:// on loopback for local)",
                );
                return None;
            }
        }
    }

    let formatted_host = if is_ip && host_unbracketed.contains(':') {
        format!("[{host_unbracketed}]")
    } else {
        host_unbracketed
    };
    let netloc = match parsed.port() {
        Some(port) => format!("{formatted_host}:{port}"),
        None => formatted_host,
    };
    let norm_path = parsed.path().trim_end_matches('/');
    Some(format!("{scheme}://{netloc}{norm_path}"))
}

pub(super) fn validate_api_key_env(
    raw: Option<&Value>,
    auth_mode: Option<AuthMode>,
    path: &str,
    errors: &mut Vec<ValidationErrorV1>,
) -> Option<String> {
    let val = match raw {
        None | Some(Value::Null) => {
            if auth_mode == Some(AuthMode::ApiKey) {
                push_err(
                    errors,
                    "missing_api_key_env",
                    path,
                    "auth_mode 'api_key' requires api_key_env referencing an environment variable name",
                );
            }
            return None;
        }
        Some(v) => v,
    };
    let Some(s) = val.as_str() else {
        push_err(
            errors,
            "invalid_api_key_env",
            path,
            "api_key_env must be an environment variable name string",
        );
        return None;
    };
    if looks_like_raw_secret(s, true) {
        push_err(
            errors,
            "embedded_secret",
            path,
            "raw API key or secret value is forbidden in config.json; reference an environment variable name instead",
        );
        return None;
    }
    if auth_mode == Some(AuthMode::Subscription) {
        push_err(
            errors,
            "unexpected_api_key_env",
            path,
            "api_key_env is not allowed when auth_mode is 'subscription'",
        );
        return None;
    }
    if !regexes().env_var.is_match(s) {
        push_err(
            errors,
            "invalid_api_key_env",
            path,
            "api_key_env must be an uppercase environment variable name like PROVIDER_API_KEY",
        );
        return None;
    }
    Some(s.to_owned())
}

pub(super) fn validate_models(raw: Option<&Value>, path: &str, errors: &mut Vec<ValidationErrorV1>) -> Vec<String> {
    let val = match raw {
        None | Some(Value::Null) => return Vec::new(),
        Some(v) => v,
    };
    let Some(list) = val.as_array() else {
        push_err(errors, "invalid_models", path, "models must be a list of model identifier strings");
        return Vec::new();
    };
    if list.len() > MAX_MODELS {
        push_err(
            errors,
            "too_many_models",
            path,
            format!("models may contain at most {MAX_MODELS} entries"),
        );
        return Vec::new();
    }
    let mut out = Vec::with_capacity(list.len());
    let mut seen = HashSet::new();
    for (idx, item) in list.iter().enumerate() {
        let item_path = format!("{path}[{idx}]");
        let Some(s) = item.as_str() else {
            push_err(errors, "invalid_model", &item_path, "model entry must be a string");
            continue;
        };
        if looks_like_raw_secret(s, false) {
            push_err(errors, "embedded_secret", &item_path, "raw secret value is forbidden in models");
            continue;
        }
        if !regexes().model_id.is_match(s) {
            push_err(
                errors,
                "invalid_model",
                &item_path,
                "model identifier contains invalid characters or length",
            );
            continue;
        }
        let folded = default_case_fold_str(s);
        if !seen.insert(folded) {
            push_err(
                errors,
                "duplicate_model",
                &item_path,
                "duplicate model identifier in models tier list",
            );
            continue;
        }
        out.push(s.to_owned());
    }
    out
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

pub(super) fn validate_caps(raw: Option<&Value>, path: &str, errors: &mut Vec<ValidationErrorV1>) -> ProviderCapsV1 {
    let mut caps = ProviderCapsV1 {
        weekly_pct: None,
        five_hour_pct: None,
        monthly_usd: None,
    };
    let val = match raw {
        None | Some(Value::Null) => return caps,
        Some(v) => v,
    };
    let Some(obj) = val.as_object() else {
        push_err(errors, "invalid_caps", path, "caps must be a JSON object or null");
        return caps;
    };
    let mut unknown_keys: Vec<&String> = obj
        .keys()
        .filter(|k| !matches!(k.as_str(), "weekly_pct" | "five_hour_pct" | "monthly_usd"))
        .collect();
    unknown_keys.sort();
    for k in unknown_keys {
        let safe = safe_field_label(k);
        push_err(
            errors,
            "unknown_cap_field",
            &format!("{path}.{safe}"),
            format!("unsupported cap key '{safe}'"),
        );
    }

    for (key, slot) in [
        ("weekly_pct", &mut caps.weekly_pct),
        ("five_hour_pct", &mut caps.five_hour_pct),
    ] {
        if let Some(v) = obj.get(key) {
            if v.is_null() {
                continue;
            }
            let Some(num) = finite_f64(v) else {
                push_err(
                    errors,
                    "invalid_cap_value",
                    &format!("{path}.{key}"),
                    format!("{key} must be a finite number in (0, 100]"),
                );
                continue;
            };
            if !(num > 0.0 && num <= 100.0) {
                push_err(
                    errors,
                    "invalid_cap_value",
                    &format!("{path}.{key}"),
                    format!("{key} must be a finite number in (0, 100]"),
                );
                continue;
            }
            let rounded = round4(num);
            if rounded <= 0.0 {
                push_err(
                    errors,
                    "invalid_cap_value",
                    &format!("{path}.{key}"),
                    format!("{key} must be a finite number in (0, 100] that rounds above 0"),
                );
                continue;
            }
            *slot = Some(rounded);
        }
    }

    if let Some(v) = obj.get("monthly_usd") {
        if !v.is_null() {
            match finite_f64(v) {
                Some(num) if (0.0..=MAX_MONTHLY_USD).contains(&num) => {
                    caps.monthly_usd = Some(round4(num));
                }
                _ => {
                    push_err(
                        errors,
                        "invalid_cap_value",
                        &format!("{path}.monthly_usd"),
                        format!("monthly_usd must be a finite number in [0, {MAX_MONTHLY_USD}]"),
                    );
                }
            }
        }
    }

    caps
}
