//! CLI runner and text status formatter for `fleet-watch providers`.

use std::collections::BTreeMap;
use std::path::Path;

use fw_core::secrets::looks_like_raw_secret;

use crate::json_strict;
use crate::path_safety::{self, ReadErrorKind};

use super::{
    regexes, validate_providers, ProviderRegistryEnvelopeV1, ProvidersOutcome,
    ValidationErrorV1, MAX_CONFIG_BYTES, PROVIDERS_SCHEMA_VERSION,
};

fn error_envelope(code: &str, message: impl Into<String>, source: &str) -> ProviderRegistryEnvelopeV1 {
    ProviderRegistryEnvelopeV1 {
        schema_version: PROVIDERS_SCHEMA_VERSION,
        ok: false,
        source: Some(source.to_owned()),
        providers: BTreeMap::new(),
        errors: vec![ValidationErrorV1 {
            code: code.to_owned(),
            path: "$".to_owned(),
            message: message.into(),
        }],
    }
}

fn env_var_present(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| !v.trim().is_empty())
}

pub fn format_summary(env: &ProviderRegistryEnvelopeV1, validate_only: bool) -> String {
    if validate_only && env.ok {
        return format!(
            "OK (schema v{}; {} provider(s))",
            env.schema_version,
            env.providers.len()
        );
    }
    if !env.ok {
        let mut lines = vec![format!(
            "providers (schema v{}): INVALID ({} error(s))",
            env.schema_version,
            env.errors.len()
        )];
        for err in &env.errors {
            lines.push(format!("  - [{}] {}: {}", err.code, err.path, err.message));
        }
        return lines.join("\n");
    }
    if env.providers.is_empty() {
        return format!("providers (schema v{}): none configured", env.schema_version);
    }
    let mut lines = vec![format!(
        "providers (schema v{}): {} configured",
        env.schema_version,
        env.providers.len()
    )];
    for (pid, row) in &env.providers {
        let status = if row.enabled { "enabled" } else { "disabled" };
        let key_state = match &row.api_key_env {
            Some(env_name) => format!(
                "env:{env_name}={}",
                if row.api_key_present { "present" } else { "missing" }
            ),
            None => "key:n/a".to_owned(),
        };
        let endpoint = row.base_url.as_deref().unwrap_or("-");
        let burn = format!(
            "burn:{}({})",
            if row.burn_mode { "on" } else { "off" },
            row.burn_model_policy.as_str()
        );
        lines.push(format!(
            "  {pid}: {status} auth={} protocol={} url={endpoint} {key_state} {burn} models={}",
            row.auth_mode.as_str(),
            row.protocol.as_str(),
            row.models.len()
        ));
    }
    lines.join("\n")
}

pub fn run_providers(
    config_path: Option<&Path>,
    skill_dir: Option<&Path>,
    provider_filter: Option<&str>,
    validate_only: bool,
) -> ProvidersOutcome {
    let mut envelope = if let Some(cfg_path) = config_path {
        match path_safety::read_bytes_safe(cfg_path, None, MAX_CONFIG_BYTES) {
            Ok(bytes) => match json_strict::parse_strict(&bytes) {
                Ok(val) => {
                    let mut env = validate_providers(&val, env_var_present);
                    env.source = Some("present".to_owned());
                    env
                }
                Err(_) => error_envelope(
                    "config_unreadable:malformed",
                    "config is malformed JSON",
                    "error",
                ),
            },
            Err(ReadErrorKind::Missing) => {
                error_envelope("config_missing", "config file does not exist", "missing")
            }
            Err(kind) => error_envelope(
                &format!("config_unreadable:{}", kind.as_code()),
                format!("config is {}", kind.as_code()),
                "error",
            ),
        }
    } else {
        let dir = skill_dir.expect("skill_dir required when config_path is None");
        match path_safety::prepare_safe_path(dir, true) {
            Ok((root, true)) => {
                let cfg = root.join("config.json");
                match path_safety::read_bytes_safe(&cfg, Some(&root), MAX_CONFIG_BYTES) {
                    Ok(bytes) => match json_strict::parse_strict(&bytes) {
                        Ok(val) => {
                            let mut env = validate_providers(&val, env_var_present);
                            env.source = Some("present".to_owned());
                            env
                        }
                        Err(_) => error_envelope(
                            "config_unreadable:malformed",
                            "config is malformed JSON",
                            "error",
                        ),
                    },
                    Err(ReadErrorKind::Missing) => ProviderRegistryEnvelopeV1 {
                        schema_version: PROVIDERS_SCHEMA_VERSION,
                        ok: true,
                        source: Some("missing".to_owned()),
                        providers: BTreeMap::new(),
                        errors: Vec::new(),
                    },
                    Err(kind) => error_envelope(
                        &format!("config_unreadable:{}", kind.as_code()),
                        format!("config is {}", kind.as_code()),
                        "error",
                    ),
                }
            }
            Ok((_, false)) | Err(ReadErrorKind::Missing) => {
                error_envelope("skill_dir_missing", "skill directory does not exist", "error")
            }
            Err(kind) => error_envelope(
                &format!("config_unreadable:{}", kind.as_code()),
                format!("skill directory is {}", kind.as_code()),
                "error",
            ),
        }
    };

    if envelope.ok {
        if let Some(pid) = provider_filter {
            if let Some(found) = envelope.providers.remove(pid) {
                let mut single = BTreeMap::new();
                single.insert(pid.to_owned(), found);
                envelope.providers = single;
            } else {
                let safe_pid = if looks_like_raw_secret(pid, true) {
                    "<redacted>"
                } else if regexes().provider_id.is_match(pid) {
                    pid
                } else {
                    "<invalid>"
                };
                envelope.ok = false;
                envelope.providers.clear();
                envelope.errors.push(ValidationErrorV1 {
                    code: "provider_not_found".to_owned(),
                    path: format!("providers.{safe_pid}"),
                    message: format!("provider '{safe_pid}' is not configured"),
                });
            }
        }
    }

    let text_output = format_summary(&envelope, validate_only);
    let exit_code = if envelope.ok { 0 } else { crate::EXIT_INVALID_ARGS };
    ProvidersOutcome {
        exit_code,
        envelope,
        text_output,
    }
}
