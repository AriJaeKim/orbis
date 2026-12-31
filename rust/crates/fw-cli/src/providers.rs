//! `fleet-watch providers [--validate] [--provider ID] [--json] [--skill-dir DIR | --config PATH]`
//!
//! Versioned BYO-subscription, BYOK (`api_key`), and local provider registry validator (schema v1).
//! Full parity with `docs/PROVIDERS_SCHEMA.md` and `usage-ledger/scripts/provider_registry.py`.

use std::collections::{BTreeMap, HashSet};
use std::net::IpAddr;
use std::path::Path;
use std::sync::OnceLock;

use caseless::default_case_fold_str;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use url::Url;

use fw_core::secrets::{is_forbidden_secret_field, looks_like_raw_secret};

use crate::json_strict::{self, finite_f64, strict_i64};
use crate::path_safety::{self, ReadErrorKind};

pub const PROVIDERS_SCHEMA_VERSION: u32 = 1;
const MAX_CONFIG_BYTES: usize = 4 * 1024 * 1024;
const MAX_PROVIDERS: usize = 64;
const MAX_MODELS: usize = 64;
const MAX_LABEL_CHARS: usize = 80;
const MAX_URL_CHARS: usize = 512;
const MAX_MONTHLY_USD: f64 = 1_000_000.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    Subscription,
    ApiKey,
    Local,
}

impl AuthMode {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "subscription" => Some(Self::Subscription),
            "api_key" => Some(Self::ApiKey),
            "local" => Some(Self::Local),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Subscription => "subscription",
            Self::ApiKey => "api_key",
            Self::Local => "local",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    Anthropic,
    Openai,
    Gemini,
    Cli,
    Custom,
}

impl Protocol {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "anthropic" => Some(Self::Anthropic),
            "openai" => Some(Self::Openai),
            "gemini" => Some(Self::Gemini),
            "cli" => Some(Self::Cli),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::Openai => "openai",
            Self::Gemini => "gemini",
            Self::Cli => "cli",
            Self::Custom => "custom",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BurnModelPolicy {
    TaskAligned,
    HigherEffort,
    Highest,
}

impl BurnModelPolicy {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "task_aligned" => Some(Self::TaskAligned),
            "higher_effort" => Some(Self::HigherEffort),
            "highest" => Some(Self::Highest),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::TaskAligned => "task_aligned",
            Self::HigherEffort => "higher_effort",
            Self::Highest => "highest",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderCapsV1 {
    pub weekly_pct: Option<f64>,
    pub five_hour_pct: Option<f64>,
    pub monthly_usd: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NormalizedProviderV1 {
    pub id: String,
    pub schema_version: u32,
    pub enabled: bool,
    pub display_name: Option<String>,
    pub auth_mode: AuthMode,
    pub protocol: Protocol,
    pub base_url: Option<String>,
    pub api_key_env: Option<String>,
    pub api_key_present: bool,
    pub unmetered: bool,
    pub models: Vec<String>,
    pub burn_mode: bool,
    pub burn_model_policy: BurnModelPolicy,
    pub caps: ProviderCapsV1,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidationErrorV1 {
    pub code: String,
    pub path: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderRegistryEnvelopeV1 {
    pub schema_version: u32,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub providers: BTreeMap<String, NormalizedProviderV1>,
    pub errors: Vec<ValidationErrorV1>,
}

pub struct ProvidersOutcome {
    pub exit_code: i32,
    pub envelope: ProviderRegistryEnvelopeV1,
    pub text_output: String,
}

struct Regexes {
    provider_id: Regex,
    env_var: Regex,
    model_id: Regex,
    dns_host: Regex,
}

fn regexes() -> &'static Regexes {
    static RE: OnceLock<Regexes> = OnceLock::new();
    RE.get_or_init(|| Regexes {
        provider_id: Regex::new(r"^[a-z0-9][a-z0-9_-]{0,63}$").unwrap(),
        env_var: Regex::new(r"^[A-Z][A-Z0-9_]{1,127}$").unwrap(),
        model_id: Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._:/@-]{0,127}$").unwrap(),
        dns_host: Regex::new(
            r"^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?)*$",
        )
        .unwrap(),
    })
}

fn has_control_chars(s: &str) -> bool {
    s.chars().any(|c| (c as u32) < 32 || (c as u32) == 127)
}

fn is_allowed_provider_field(key: &str) -> bool {
    matches!(
        key,
        "schema_version"
            | "enabled"
            | "display_name"
            | "auth_mode"
            | "protocol"
            | "base_url"
            | "api_key_env"
            | "models"
            | "burn_mode"
            | "burn_model_policy"
            | "caps"
    )
}

fn push_err(errors: &mut Vec<ValidationErrorV1>, code: &str, path: &str, message: impl Into<String>) {
    errors.push(ValidationErrorV1 {
        code: code.to_owned(),
        path: path.to_owned(),
        message: message.into(),
    });
}

fn safe_field_label(key: &str) -> String {
    if key.len() <= 40 && !has_control_chars(key) && !looks_like_raw_secret(key, true) {
        key.to_owned()
    } else {
        "<redacted>".to_owned()
    }
}

fn validate_schema_version(val: &Value, path: &str, errors: &mut Vec<ValidationErrorV1>) -> u32 {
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

fn validate_display_name(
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

fn validate_base_url(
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

fn validate_api_key_env(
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

fn validate_models(raw: Option<&Value>, path: &str, errors: &mut Vec<ValidationErrorV1>) -> Vec<String> {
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

fn validate_caps(raw: Option<&Value>, path: &str, errors: &mut Vec<ValidationErrorV1>) -> ProviderCapsV1 {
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validates_byok_and_local_and_rejects_raw_secrets() {
        let valid = json!({
            "providers_schema_version": 1,
            "burn_mode": { "openrouter": true },
            "providers": {
                "openrouter": {
                    "display_name": "OpenRouter",
                    "auth_mode": "api_key",
                    "protocol": "openai",
                    "base_url": "https://openrouter.ai/api/v1/",
                    "api_key_env": "OPENROUTER_API_KEY",
                    "models": ["anthropic/claude-sonnet-4"],
                    "caps": { "monthly_usd": 50.0 }
                },
                "local-lm": {
                    "auth_mode": "local",
                    "protocol": "openai",
                    "base_url": "http://127.0.0.1:8443/v1/"
                }
            }
        });
        let res = validate_providers(&valid, |name| name == "OPENROUTER_API_KEY");
        assert!(res.ok, "{:?}", res.errors);
        assert_eq!(res.providers["openrouter"].base_url.as_deref(), Some("https://openrouter.ai/api/v1"));
        assert!(res.providers["openrouter"].api_key_present);
        assert!(res.providers["openrouter"].burn_mode);
        assert!(res.providers["local-lm"].unmetered);

        let leaked_key = ["sk", "-proj-", "secret1234567890"].concat();
        let leaked = json!({
            "providers": {
                "bad": {
                    "auth_mode": "api_key",
                    "protocol": "openai",
                    "api_key_env": leaked_key
                }
            }
        });
        let bad_res = validate_providers(&leaked, |_| false);
        assert!(!bad_res.ok);
        assert!(bad_res.providers.is_empty());
        assert_eq!(bad_res.errors[0].code, "embedded_secret");
        assert!(!bad_res.errors[0].message.contains(["sk", "-proj-"].concat().as_str()));
    }

    #[test]
    fn hyphenated_and_camel_case_credential_fields_are_forbidden() {
        for field in ["x-api-key", "accessToken", "clientSecret", "headers", "API-KEY"] {
            let cfg = json!({"providers": {"p": {
                "auth_mode": "api_key", "protocol": "openai", "api_key_env": "P_KEY",
                field: "v"
            }}});
            let res = validate_providers(&cfg, |_| true);
            assert!(
                res.errors.iter().any(|e| e.code == "forbidden_secret_field"),
                "{field}: {:?}",
                res.errors
            );
        }
        for field in [
            "schema_version", "enabled", "display_name", "auth_mode", "protocol", "base_url",
            "api_key_env", "models", "burn_mode", "burn_model_policy", "caps",
        ] {
            assert!(is_allowed_provider_field(field) && !is_forbidden_secret_field(field), "{field}");
        }
    }
}
