//! `fleet-watch providers [--validate] [--provider ID] [--json] [--skill-dir DIR | --config PATH]`
//!
//! Versioned BYO-subscription, BYOK (`api_key`), and local provider registry validator (schema v1).
//! Full parity with `docs/PROVIDERS_SCHEMA.md` and `usage-ledger/scripts/provider_registry.py`.

use std::collections::BTreeMap;
use std::sync::OnceLock;
use fw_core::secrets::looks_like_raw_secret;

use regex::Regex;
use serde::{Deserialize, Serialize};



pub const PROVIDERS_SCHEMA_VERSION: u32 = 1;
pub(super) const MAX_CONFIG_BYTES: usize = 4 * 1024 * 1024;
pub(super) const MAX_PROVIDERS: usize = 64;
pub(super) const MAX_MODELS: usize = 64;
pub(super) const MAX_LABEL_CHARS: usize = 80;
pub(super) const MAX_URL_CHARS: usize = 512;
pub(super) const MAX_MONTHLY_USD: f64 = 1_000_000.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    Subscription,
    ApiKey,
    Local,
}

impl AuthMode {
    pub(super) fn parse(s: &str) -> Option<Self> {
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
    pub(super) fn parse(s: &str) -> Option<Self> {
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
    pub(super) fn parse(s: &str) -> Option<Self> {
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

pub(super) struct Regexes {
    pub(super) provider_id: Regex,
    pub(super) env_var: Regex,
    pub(super) model_id: Regex,
    pub(super) dns_host: Regex,
}

pub(super) fn regexes() -> &'static Regexes {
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

pub(super) fn is_allowed_provider_field(key: &str) -> bool {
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

pub(super) fn push_err(errors: &mut Vec<ValidationErrorV1>, code: &str, path: &str, message: impl Into<String>) {
    errors.push(ValidationErrorV1 {
        code: code.to_owned(),
        path: path.to_owned(),
        message: message.into(),
    });
}

pub(super) fn safe_field_label(key: &str) -> String {
    if key.len() <= 40 && !has_control_chars(key) && !looks_like_raw_secret(key, true) {
        key.to_owned()
    } else {
        "<redacted>".to_owned()
    }
}

mod catalog;
mod fields;
mod status;

pub use catalog::validate_providers;
pub use status::{format_summary, run_providers};

#[cfg(test)]
mod tests;
