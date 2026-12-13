use super::endpoint::{
    CloudByokProvider, EndpointPolicy, ValidatedEndpoint, parse_allowed_origins,
    parse_and_validate_endpoint,
};
use super::error::{NativeHarnessError, sanitize_error_text};
use super::secrets::validate_env_var_name;
use super::{
    DEFAULT_BONSAI_BASE_URL, DEFAULT_BONSAI_MODEL, DEFAULT_OLLAMA_BASE_URL,
    DEFAULT_QWEN4_ABLITERATED_BASE_URL, DEFAULT_QWEN4_ABLITERATED_COLAB_A100_BASE_URL,
    DEFAULT_QWEN4_ABLITERATED_COLAB_G4_BASE_URL, DEFAULT_QWEN4_ABLITERATED_COLAB_H100_BASE_URL,
    DEFAULT_QWEN4_ABLITERATED_COLAB_L4_BASE_URL, DEFAULT_QWEN4_ABLITERATED_COLAB_MODEL,
    DEFAULT_QWEN4_ABLITERATED_COLAB_T4_BASE_URL, DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL,
};
use crate::threads::validate_model;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Supported direct OpenAI-compatible provider targets for standalone Fleet Watch.
///
/// Never stores raw API keys: cloud BYOK variants store only the validated environment
/// variable name (`api_key_env`), resolved on demand through [`SecretProvider`].
///
/// Its [`fmt::Debug`] implementation is metadata-only (variant kind and field lengths): an
/// unvalidated target may carry a pasted credential in `api_key_env` or `base_url`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NativeProviderTarget {
    /// Local Bonsai `llama-server` on loopback (default `http://127.0.0.1:8089`, `bonsai-2.5-27b`).
    BonsaiLocal { base_url: String, model: String },
    /// Local or Colab-tunneled Qwen4-35B-A3B Abliterated `llama-server` on loopback
    /// (`http://127.0.0.1:8096` local PC, `8097`–`8101` Colab GPU tunnels).
    Qwen4AbliteratedLocal { base_url: String, model: String },
    /// Local Ollama OpenAI-compatible server on loopback (e.g., `http://127.0.0.1:11434`).
    OllamaLocal { base_url: String, model: String },
    /// OpenAI, OpenRouter, or any OpenAI-compatible HTTPS BYOK API-key endpoint.
    OpenAiApiKey {
        base_url: String,
        model: String,
        api_key_env: String,
    },
    /// Google Cloud Vertex / Gemini OpenAI-compatible HTTPS BYOK API-key endpoint.
    GeminiVertexByok {
        base_url: String,
        model: String,
        api_key_env: String,
    },
}

impl fmt::Debug for NativeProviderTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self {
            Self::BonsaiLocal { .. } => "BonsaiLocal",
            Self::Qwen4AbliteratedLocal { .. } => "Qwen4AbliteratedLocal",
            Self::OllamaLocal { .. } => "OllamaLocal",
            Self::OpenAiApiKey { .. } => "OpenAiApiKey",
            Self::GeminiVertexByok { .. } => "GeminiVertexByok",
        };
        f.debug_struct("NativeProviderTarget")
            .field("kind", &kind)
            .field("base_url_len", &self.base_url().len())
            .field("model_len", &self.model().len())
            .field("api_key_env_len", &self.api_key_env().map(str::len))
            .finish()
    }
}

impl Default for NativeProviderTarget {
    fn default() -> Self {
        Self::bonsai_local_default()
    }
}

impl NativeProviderTarget {
    /// Construct the default local Bonsai `llama-server` target
    /// (`http://127.0.0.1:8089`, `bonsai-2.5-27b`).
    pub fn bonsai_local_default() -> Self {
        Self::BonsaiLocal {
            base_url: DEFAULT_BONSAI_BASE_URL.to_owned(),
            model: DEFAULT_BONSAI_MODEL.to_owned(),
        }
    }

    /// Construct a local Ollama target with the default loopback base URL.
    pub fn ollama_local(model: impl Into<String>) -> Self {
        Self::OllamaLocal {
            base_url: DEFAULT_OLLAMA_BASE_URL.to_owned(),
            model: model.into(),
        }
    }

    /// Construct the default local PC Qwen4-35B-A3B Abliterated target
    /// (`http://127.0.0.1:8096`, `qwen4-35b-abliterated-ud-iq4_xs`).
    pub fn qwen4_abliterated_local() -> Self {
        Self::Qwen4AbliteratedLocal {
            base_url: DEFAULT_QWEN4_ABLITERATED_BASE_URL.to_owned(),
            model: DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL.to_owned(),
        }
    }

    /// Return the loopback base URL for a Qwen4-35B-A3B Abliterated Colab GPU tier (`8097`–`8101`).
    pub const fn qwen4_abliterated_colab_base_url(
        tier: crate::colab_routes::GpuTier,
    ) -> &'static str {
        match tier {
            crate::colab_routes::GpuTier::A100 => DEFAULT_QWEN4_ABLITERATED_COLAB_A100_BASE_URL,
            crate::colab_routes::GpuTier::L4 => DEFAULT_QWEN4_ABLITERATED_COLAB_L4_BASE_URL,
            crate::colab_routes::GpuTier::T4 => DEFAULT_QWEN4_ABLITERATED_COLAB_T4_BASE_URL,
            crate::colab_routes::GpuTier::H100 => DEFAULT_QWEN4_ABLITERATED_COLAB_H100_BASE_URL,
            crate::colab_routes::GpuTier::G4 => DEFAULT_QWEN4_ABLITERATED_COLAB_G4_BASE_URL,
        }
    }

    /// Construct a Colab loopback Qwen4-35B-A3B Abliterated target for `tier`
    /// (`http://127.0.0.1:8097`–`8101`, `qwen4-35b-abliterated-ud-iq4-xs`).
    pub fn qwen4_abliterated_colab(tier: crate::colab_routes::GpuTier) -> Self {
        Self::Qwen4AbliteratedLocal {
            base_url: Self::qwen4_abliterated_colab_base_url(tier).to_owned(),
            model: DEFAULT_QWEN4_ABLITERATED_COLAB_MODEL.to_owned(),
        }
    }

    /// Construct and validate a Qwen4-35B-A3B Abliterated loopback target fail-closed.
    ///
    /// Rejects non-loopback hosts, embedded credentials, query strings, path traversal,
    /// and invalid or forbidden model names.
    pub fn qwen4_abliterated_validated(
        base_url: impl Into<String>,
        model: impl Into<String>,
    ) -> Result<(Self, ValidatedEndpoint), NativeHarnessError> {
        let target = Self::Qwen4AbliteratedLocal {
            base_url: base_url.into(),
            model: model.into(),
        };
        let endpoint = target.validate()?;
        Ok((target, endpoint))
    }

    /// Target model identifier.
    pub fn model(&self) -> &str {
        match self {
            Self::BonsaiLocal { model, .. }
            | Self::Qwen4AbliteratedLocal { model, .. }
            | Self::OllamaLocal { model, .. }
            | Self::OpenAiApiKey { model, .. }
            | Self::GeminiVertexByok { model, .. } => model,
        }
    }

    /// Configured base URL string.
    pub fn base_url(&self) -> &str {
        match self {
            Self::BonsaiLocal { base_url, .. }
            | Self::Qwen4AbliteratedLocal { base_url, .. }
            | Self::OllamaLocal { base_url, .. }
            | Self::OpenAiApiKey { base_url, .. }
            | Self::GeminiVertexByok { base_url, .. } => base_url,
        }
    }

    /// Configured API-key environment variable name, if this target requires BYOK auth.
    pub fn api_key_env(&self) -> Option<&str> {
        match self {
            Self::BonsaiLocal { .. }
            | Self::Qwen4AbliteratedLocal { .. }
            | Self::OllamaLocal { .. } => None,
            Self::OpenAiApiKey { api_key_env, .. } | Self::GeminiVertexByok { api_key_env, .. } => {
                Some(api_key_env)
            }
        }
    }

    /// Validate URL scheme/host rules, origin allowlist, model policy, and env-var safety,
    /// returning the canonicalized chat-completions [`ValidatedEndpoint`].
    ///
    /// Cloud BYOK targets are bound to their default official HTTPS origins (`api.openai.com`
    /// for `OpenAiApiKey`; `generativelanguage.googleapis.com` and `*-aiplatform.googleapis.com`
    /// for `GeminiVertexByok`). Use [`Self::validate_with_allowed_origins`] to supply an
    /// explicit operator-configured `allowed_origins` list.
    pub fn validate(&self) -> Result<ValidatedEndpoint, NativeHarnessError> {
        self.validate_with_allowed_origins(&[])
    }

    /// Validate this target using an explicit operator-configured `allowed_origins` list.
    ///
    /// When `allowed_origins` is empty, cloud BYOK targets are restricted to their default
    /// official HTTPS origins. When `allowed_origins` is non-empty, every entry must be a
    /// valid public `https://` origin and the target endpoint must match one of them.
    /// Loopback, private, link-local, and non-public hosts/IPs are unconditionally rejected
    /// for cloud BYOK targets regardless of `allowed_origins`.
    pub fn validate_with_allowed_origins(
        &self,
        allowed_origins: &[String],
    ) -> Result<ValidatedEndpoint, NativeHarnessError> {
        validate_target_model(self.model())?;

        match self {
            Self::BonsaiLocal { base_url, .. }
            | Self::Qwen4AbliteratedLocal { base_url, .. }
            | Self::OllamaLocal { base_url, .. } => {
                parse_and_validate_endpoint(base_url, EndpointPolicy::LoopbackOnly)
            }
            Self::OpenAiApiKey {
                base_url,
                api_key_env,
                ..
            } => {
                validate_env_var_name(api_key_env)?;
                let origins = parse_allowed_origins(allowed_origins)?;
                parse_and_validate_endpoint(
                    base_url,
                    EndpointPolicy::CloudByok {
                        provider: CloudByokProvider::OpenAi,
                        allowed_origins: &origins,
                    },
                )
            }
            Self::GeminiVertexByok {
                base_url,
                api_key_env,
                ..
            } => {
                validate_env_var_name(api_key_env)?;
                let origins = parse_allowed_origins(allowed_origins)?;
                parse_and_validate_endpoint(
                    base_url,
                    EndpointPolicy::CloudByok {
                        provider: CloudByokProvider::GeminiVertex,
                        allowed_origins: &origins,
                    },
                )
            }
        }
    }
}

/// Returns `true` if `model` matches any form of the forbidden `gemini-4-carbon` model.
pub fn is_forbidden_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    lower.contains("gemini-4-carbon") || lower.contains("gemini_4_carbon")
}

fn validate_target_model(model: &str) -> Result<(), NativeHarnessError> {
    if is_forbidden_model(model) {
        return Err(NativeHarnessError::ForbiddenModel(sanitize_error_text(
            model.trim(),
            None,
        )));
    }
    validate_model(model)
        .map_err(|e| NativeHarnessError::InvalidConfig(sanitize_error_text(&e.to_string(), None)))
}
