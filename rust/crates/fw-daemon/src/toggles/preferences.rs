use super::*;
use crate::provider_ingest::{self, CustomProviderKind};
use fw_core::secrets::looks_like_raw_secret;
use std::num::NonZeroU64;

const MAX_ENDPOINT_BYTES: usize = 200;
const MAX_CORE_ENDPOINT_BYTES: usize = 512;
const MAX_PROVIDER_MODEL_BYTES: usize = 80;
const MAX_ENV_NAME_BYTES: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExperienceLevel {
    Default,
    Vibe,
    Engineer,
    Complex,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderAuth {
    None,
    CliOauth,
    ApiKeyEnv,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderEffort {
    Low,
    Medium,
    High,
    Xhigh,
}

/// Strict inbound patch payload for `POST` / `PATCH /v1/toggles` (rejects unknown fields & explicit null).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderGranularityPatch {
    #[serde(default, deserialize_with = "present")]
    pub endpoint: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub model: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub effort: Option<ProviderEffort>,
    #[serde(default, deserialize_with = "present")]
    pub auth_mode: Option<ProviderAuth>,
    #[serde(default, deserialize_with = "present")]
    pub env_var_name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub stream_limit: Option<Option<NonZeroU64>>,
}

impl ProviderGranularityPatch {
    // Apply the editor ceiling only to new writes. Legacy snapshots remain readable.
    pub(super) fn validate_stream_limit(&self) -> Result<(), ToggleError> {
        if self.stream_limit.flatten().is_some_and(|n| n.get() > MAX_PARALLEL_STREAMS) {
            return Err(ToggleError::InvalidInput("invalid_provider_stream_limit"));
        }
        Ok(())
    }
}

impl From<ProviderGranularityPatch> for ProviderGranularity {
    fn from(p: ProviderGranularityPatch) -> Self {
        Self {
            endpoint: p.endpoint,
            model: p.model,
            effort: p.effort,
            auth_mode: p.auth_mode,
            env_var_name: p.env_var_name,
            stream_limit: p.stream_limit,
        }
    }
}

/// Sparse per-provider overrides. Empty text restores the provider default.
/// A missing stream limit keeps the previous value, null means unlimited.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderGranularity {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<ProviderEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_mode: Option<ProviderAuth>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_var_name: Option<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub stream_limit: Option<Option<NonZeroU64>>,
}

impl ProviderGranularity {
    pub(in crate::toggles) fn merge(&mut self, patch: &Self) {
        if patch.endpoint.is_some() {
            self.endpoint.clone_from(&patch.endpoint);
        }
        if patch.model.is_some() {
            self.model.clone_from(&patch.model);
        }
        if patch.env_var_name.is_some() {
            self.env_var_name.clone_from(&patch.env_var_name);
        }
        self.effort = patch.effort.or(self.effort);
        self.auth_mode = patch.auth_mode.or(self.auth_mode);
        self.stream_limit = patch.stream_limit.or(self.stream_limit);
    }

    fn validate(&self) -> Result<(), ToggleError> {
        if let Some(endpoint) = &self.endpoint
            && !endpoint.is_empty()
            && (endpoint.len() > MAX_ENDPOINT_BYTES
                || endpoint.trim() != endpoint
                || provider_ingest::validate_provider_base_url(
                    CustomProviderKind::OpenaiCompatible,
                    endpoint,
                )
                .is_err())
        {
            return Err(ToggleError::InvalidInput("invalid_provider_endpoint"));
        }
        if let Some(model) = &self.model
            && !model.is_empty()
            && (model.len() > MAX_PROVIDER_MODEL_BYTES
                || model.trim() != model
                || provider_ingest::validate_model_id(model).is_err())
        {
            return Err(ToggleError::InvalidInput("invalid_provider_model"));
        }
        if let Some(name) = &self.env_var_name
            && !name.is_empty()
            && (name.len() > MAX_ENV_NAME_BYTES
                || provider_ingest::validate_env_var_syntax(name).is_err()
                || looks_like_raw_secret(&name.to_ascii_lowercase(), true))
        {
            return Err(ToggleError::InvalidInput("invalid_env_var_name"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoreMode {
    Bundled,
    Custom,
}

/// Strict inbound patch for custom core (rejects unknown fields such as `"verified": true`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomCorePatch {
    pub mode: CoreMode,
    #[serde(default)]
    pub endpoint: String,
}

impl From<CustomCorePatch> for CustomCore {
    fn from(p: CustomCorePatch) -> Self {
        Self {
            mode: p.mode,
            endpoint: p.endpoint,
        }
    }
}

/// Store preferences only. A client cannot persist a claim that a core is verified.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomCore {
    pub mode: CoreMode,
    #[serde(default)]
    pub endpoint: String,
}

impl CustomCore {
    fn valid(&self) -> bool {
        let endpoint = self.endpoint.as_str();
        if endpoint.is_empty() {
            return self.mode == CoreMode::Bundled;
        }
        if endpoint.len() > MAX_CORE_ENDPOINT_BYTES || looks_like_raw_secret(endpoint, false) {
            return false;
        }
        if let Some((scheme, rest)) = endpoint.split_once("://") {
            return match scheme {
                // The shared URL validator restricts HTTP to canonical loopback hosts.
                "http" | "https" | "ws" | "wss" => {
                    endpoint.trim() == endpoint
                        && provider_ingest::validate_provider_base_url(
                            CustomProviderKind::OpenaiCompatible,
                            &format!("http://{rest}"),
                        )
                        .is_ok()
                }
                "unix" => rest.starts_with('/') && valid_local_path(rest),
                _ => false,
            };
        }
        valid_local_path(endpoint)
    }
}

fn valid_local_path(path: &str) -> bool {
    let windows = path
        .split_once(':')
        .filter(|(drive, _)| matches!(drive.as_bytes(), [letter] if letter.is_ascii_alphabetic()));
    let path = match windows {
        Some((_, tail)) => tail.replace('\\', "/"),
        None => path.to_owned(),
    };
    path.strip_prefix('/').is_some_and(|tail| {
        tail.split('/').all(|part| {
            !part.is_empty()
                && !part.ends_with('.')
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
    })
}

pub(super) fn validate_preferences<'a>(
    core: Option<&CustomCore>,
    providers: impl ExactSizeIterator<Item = (&'a String, Option<&'a ProviderGranularity>)>,
    quick: impl ExactSizeIterator<Item = &'a String>,
) -> Result<(), ToggleError> {
    if core.is_some_and(|c| !c.valid()) {
        return Err(ToggleError::InvalidInput("invalid_custom_core"));
    }
    if providers.len() > MAX_TOGGLE_PROVIDERS || quick.len() > MAX_TOGGLE_PROVIDERS {
        return Err(ToggleError::TooManyProviders);
    }
    for (key, prefs) in providers.chain(quick.map(|key| (key, None))) {
        if !validate_provider_key(key) {
            return Err(ToggleError::InvalidInput("invalid_provider_key"));
        }
        if let Some(prefs) = prefs {
            prefs.validate()?;
        }
    }
    Ok(())
}
