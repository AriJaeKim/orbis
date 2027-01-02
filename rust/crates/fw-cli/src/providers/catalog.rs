//! Provider registry entry and document validation.

use std::collections::BTreeMap;

use fw_core::secrets::{is_forbidden_secret_field, looks_like_raw_secret};
use serde_json::{Map, Value};

use super::fields::{
    validate_api_key_env, validate_base_url, validate_caps, validate_display_name,
    validate_models, validate_schema_version,
};
use super::{
    is_allowed_provider_field, push_err, regexes, safe_field_label, AuthMode,
    BurnModelPolicy, NormalizedProviderV1, Protocol, ProviderRegistryEnvelopeV1,
    ValidationErrorV1, MAX_PROVIDERS, PROVIDERS_SCHEMA_VERSION,
};

fn legacy_burn_default(config: &Map<String, Value>, provider_id: &str) -> bool {
    config
        .get("burn_mode")
        .and_then(Value::as_object)
        .and_then(|m| m.get(provider_id))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn validate_provider_entry<F>(
    provider_id: &str,
    raw: &Value,
    config: &Map<String, Value>,
    env_present: &F,
    errors: &mut Vec<ValidationErrorV1>,
) -> Option<NormalizedProviderV1>
where
    F: Fn(&str) -> bool,
{
    let base_path = format!("providers.{provider_id}");
    let Some(obj) = raw.as_object() else {
        push_err(
            errors,
            "invalid_provider_entry",
            &base_path,
            "provider entry must be a JSON object",
        );
        return None;
    };

    let mut sorted_keys: Vec<&String> = obj.keys().collect();
    sorted_keys.sort();
    for key in sorted_keys {
        if is_forbidden_secret_field(key) {
            let safe = safe_field_label(key);
            push_err(
                errors,
                "forbidden_secret_field",
                &format!("{base_path}.{safe}"),
                format!("raw credential field '{safe}' is forbidden; use api_key_env"),
            );
        } else if !is_allowed_provider_field(key) {
            let safe = safe_field_label(key);
            push_err(
                errors,
                "unknown_field",
                &format!("{base_path}.{safe}"),
                format!("unsupported provider field '{safe}'"),
            );
        }
    }

    let version = match obj.get("schema_version") {
        Some(v) => validate_schema_version(v, &format!("{base_path}.schema_version"), errors),
        None => PROVIDERS_SCHEMA_VERSION,
    };

    let enabled = match obj.get("enabled") {
        None => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            push_err(
                errors,
                "invalid_enabled",
                &format!("{base_path}.enabled"),
                "enabled must be a boolean",
            );
            true
        }
    };

    let display_name = validate_display_name(
        obj.get("display_name"),
        &format!("{base_path}.display_name"),
        errors,
    );

    let auth_mode = obj
        .get("auth_mode")
        .and_then(Value::as_str)
        .and_then(AuthMode::parse);
    if auth_mode.is_none() {
        push_err(
            errors,
            "invalid_auth_mode",
            &format!("{base_path}.auth_mode"),
            "auth_mode must be one of: subscription, api_key, local",
        );
    }

    let protocol = obj
        .get("protocol")
        .and_then(Value::as_str)
        .and_then(Protocol::parse);
    if protocol.is_none() {
        push_err(
            errors,
            "invalid_protocol",
            &format!("{base_path}.protocol"),
            "protocol must be one of: anthropic, openai, gemini, cli, custom",
        );
    }

    let base_url = validate_base_url(
        obj.get("base_url"),
        auth_mode,
        &format!("{base_path}.base_url"),
        errors,
    );
    let api_key_env = validate_api_key_env(
        obj.get("api_key_env"),
        auth_mode,
        &format!("{base_path}.api_key_env"),
        errors,
    );
    let models = validate_models(obj.get("models"), &format!("{base_path}.models"), errors);

    let burn_mode = match obj.get("burn_mode") {
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            push_err(
                errors,
                "invalid_burn_mode",
                &format!("{base_path}.burn_mode"),
                "burn_mode must be a boolean",
            );
            false
        }
        None => legacy_burn_default(config, provider_id),
    };

    let burn_model_policy = match obj.get("burn_model_policy") {
        None => BurnModelPolicy::TaskAligned,
        Some(v) => match v.as_str().and_then(BurnModelPolicy::parse) {
            Some(p) => p,
            None => {
                push_err(
                    errors,
                    "invalid_burn_model_policy",
                    &format!("{base_path}.burn_model_policy"),
                    "burn_model_policy must be one of: task_aligned, higher_effort, highest",
                );
                BurnModelPolicy::TaskAligned
            }
        },
    };

    let caps = validate_caps(obj.get("caps"), &format!("{base_path}.caps"), errors);

    let api_key_present = api_key_env.as_deref().is_some_and(env_present);

    Some(NormalizedProviderV1 {
        id: provider_id.to_owned(),
        schema_version: version,
        enabled,
        display_name,
        auth_mode: auth_mode?,
        protocol: protocol?,
        base_url,
        api_key_env,
        api_key_present,
        unmetered: auth_mode == Some(AuthMode::Local),
        models,
        burn_mode,
        burn_model_policy,
        caps,
    })
}

/// Validate a parsed JSON config value without I/O.
pub fn validate_providers<F>(config: &Value, env_present: F) -> ProviderRegistryEnvelopeV1
where
    F: Fn(&str) -> bool,
{
    let mut errors = Vec::new();
    let Some(cfg_obj) = config.as_object() else {
        push_err(&mut errors, "invalid_config", "$", "config must be a JSON object");
        return ProviderRegistryEnvelopeV1 {
            schema_version: PROVIDERS_SCHEMA_VERSION,
            ok: false,
            source: None,
            providers: BTreeMap::new(),
            errors,
        };
    };

    if let Some(ver) = cfg_obj.get("providers_schema_version") {
        validate_schema_version(ver, "providers_schema_version", &mut errors);
    }

    let raw_providers = match cfg_obj.get("providers") {
        None | Some(Value::Null) => {
            return ProviderRegistryEnvelopeV1 {
                schema_version: PROVIDERS_SCHEMA_VERSION,
                ok: errors.is_empty(),
                source: None,
                providers: BTreeMap::new(),
                errors,
            };
        }
        Some(v) => v,
    };

    let Some(prov_map) = raw_providers.as_object() else {
        push_err(
            &mut errors,
            "invalid_providers_block",
            "providers",
            "providers must be a JSON object or null",
        );
        return ProviderRegistryEnvelopeV1 {
            schema_version: PROVIDERS_SCHEMA_VERSION,
            ok: false,
            source: None,
            providers: BTreeMap::new(),
            errors,
        };
    };

    if prov_map.len() > MAX_PROVIDERS {
        push_err(
            &mut errors,
            "too_many_providers",
            "providers",
            format!("providers may contain at most {MAX_PROVIDERS} entries"),
        );
        return ProviderRegistryEnvelopeV1 {
            schema_version: PROVIDERS_SCHEMA_VERSION,
            ok: false,
            source: None,
            providers: BTreeMap::new(),
            errors,
        };
    }

    let mut keys: Vec<&String> = prov_map.keys().collect();
    keys.sort();

    let mut normalized = BTreeMap::new();
    for raw_id in keys {
        if looks_like_raw_secret(raw_id, true) {
            push_err(
                &mut errors,
                "embedded_secret",
                "providers.<redacted>",
                "raw secret or credential material is forbidden as a provider ID",
            );
            continue;
        }
        if raw_id == "schema_version" {
            push_err(
                &mut errors,
                "invalid_provider_id",
                "providers.schema_version",
                "use top-level providers_schema_version or per-provider schema_version, not as a provider ID",
            );
            continue;
        }
        if !regexes().provider_id.is_match(raw_id) {
            push_err(
                &mut errors,
                "invalid_provider_id",
                "providers.?",
                "provider ID must match ^[a-z0-9][a-z0-9_-]{0,63}$",
            );
            continue;
        }
        if let Some(entry) = validate_provider_entry(
            raw_id,
            &prov_map[raw_id],
            cfg_obj,
            &env_present,
            &mut errors,
        ) {
            normalized.insert(raw_id.clone(), entry);
        }
    }

    if !errors.is_empty() {
        return ProviderRegistryEnvelopeV1 {
            schema_version: PROVIDERS_SCHEMA_VERSION,
            ok: false,
            source: None,
            providers: BTreeMap::new(),
            errors,
        };
    }

    ProviderRegistryEnvelopeV1 {
        schema_version: PROVIDERS_SCHEMA_VERSION,
        ok: true,
        source: None,
        providers: normalized,
        errors,
    }
}
