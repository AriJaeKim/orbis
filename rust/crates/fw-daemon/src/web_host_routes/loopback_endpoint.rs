//! Loopback OpenAI-compatible fallback endpoints and Colab warm-server keys.

use super::*;
use crate::native_harness::{
    DEFAULT_QWEN4_ABLITERATED_COLAB_A100_BASE_URL, DEFAULT_QWEN4_ABLITERATED_COLAB_G4_BASE_URL,
    DEFAULT_QWEN4_ABLITERATED_COLAB_H100_BASE_URL,
};

/// One loopback-only (`http://127.0.0.1:<port>`) OpenAI-compatible fallback
/// candidate for [`HarnessPromptExecutor`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopbackPromptEndpoint {
    /// Provider label reported in [`PromptExecutionOutput::provider`] (e.g. `"qwen4"`, `"colab"`, `"bonsai"`).
    pub provider: String,
    /// Strictly `http://127.0.0.1:<port>` loopback base URL.
    pub base_url: String,
    /// Default model identifier sent to `/v1/chat/completions` when the request omits `model`.
    pub model: String,
}

impl LoopbackPromptEndpoint {
    pub(super) fn selected_model<'a>(&'a self, request: &'a ResolvedPromptRequest) -> &'a str {
        request.model.as_deref().filter(|m| !m.eq_ignore_ascii_case("auto")).unwrap_or(&self.model)
    }

    /// Construct a loopback endpoint candidate (`base_url` must be `http://127.0.0.1:<port>`).
    #[must_use]
    pub fn new(
        provider: impl Into<String>,
        base_url: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            provider: provider.into(),
            base_url: base_url.into(),
            model: model.into(),
        }
    }
}

/// Default loopback OpenAI-compatible inference servers probed by [`HarnessPromptExecutor`]
/// in priority order: Qwen4 local (`:8096`), Bonsai local (`:8089`),
/// then the five managed Colab tiers.
#[must_use]
pub fn default_loopback_prompt_endpoints() -> Vec<LoopbackPromptEndpoint> {
    vec![
        LoopbackPromptEndpoint::new(
            "qwen4",
            DEFAULT_QWEN4_ABLITERATED_BASE_URL,
            DEFAULT_QWEN4_LOCAL_MODEL,
        ),
        LoopbackPromptEndpoint::new("bonsai", DEFAULT_BONSAI_BASE_URL, DEFAULT_BONSAI_MODEL),
        LoopbackPromptEndpoint::new(
            "colab",
            DEFAULT_QWEN4_ABLITERATED_COLAB_T4_BASE_URL,
            DEFAULT_QWEN4_COLAB_T4_MODEL,
        ),
        LoopbackPromptEndpoint::new(
            "colab",
            DEFAULT_QWEN4_ABLITERATED_COLAB_L4_BASE_URL,
            DEFAULT_QWEN4_ABLITERATED_COLAB_MODEL,
        ),
        LoopbackPromptEndpoint::new("colab", DEFAULT_QWEN4_ABLITERATED_COLAB_A100_BASE_URL, DEFAULT_QWEN4_ABLITERATED_COLAB_MODEL),
        LoopbackPromptEndpoint::new("colab", DEFAULT_QWEN4_ABLITERATED_COLAB_H100_BASE_URL, DEFAULT_QWEN4_ABLITERATED_COLAB_MODEL),
        LoopbackPromptEndpoint::new("colab", DEFAULT_QWEN4_ABLITERATED_COLAB_G4_BASE_URL, DEFAULT_QWEN4_ABLITERATED_COLAB_MODEL),
    ]
}

pub(super) fn is_strict_ipv4_loopback_http_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://127.0.0.1:") else {
        return false;
    };
    let port_str = rest.split('/').next().unwrap_or_default();
    !port_str.is_empty()
        && port_str.bytes().all(|b| b.is_ascii_digit())
        && port_str.parse::<u16>().is_ok_and(|p| p > 0)
        && !rest.contains('@')
        && !rest
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
}

pub(super) fn loopback_url_port(url: &str) -> Option<u16> {
    let rest = url.strip_prefix("http://127.0.0.1:")?;
    let port_str = rest.split('/').next().unwrap_or_default();
    port_str.parse::<u16>().ok()
}

pub(crate) fn default_fw_dir() -> Option<PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(home).join(".fleet-watch"))
}

pub(super) fn colab_tiers_for_endpoint(endpoint: &LoopbackPromptEndpoint) -> Option<&'static [&'static str]> {
    match loopback_url_port(&endpoint.base_url) {
        Some(8099) => Some(&["t4"]),
        Some(8098) => Some(&["l4"]),
        Some(8097) => Some(&["a100"]),
        Some(8100) => Some(&["h100"]),
        Some(8101) => Some(&["g4"]),
        _ if endpoint.provider == "colab" => {
            let lower = endpoint.model.to_ascii_lowercase();
            if lower.contains("l4") || lower.contains("iq4") {
                Some(&["l4", "t4"])
            } else {
                Some(&["t4", "l4"])
            }
        }
        _ => None,
    }
}

/// Fail-closed reader for Colab warm-server Bearer keys:
/// `<fw_dir>/qwen4-abliterated-colab-<tier>-warm/api_key.txt`, falling back to
/// `<fw_dir>/qwen4-colab-<tier>-warm/api_key.txt`. Rejects symlinks/reparse points,
/// files > 512 bytes, non-UTF-8, empty values, or CR/LF/NUL payloads.
pub(super) fn read_colab_warm_bearer_key(
    fw_dir: &Path,
    tiers: &[&str],
) -> Result<Option<SecretValue>, PromptError> {
    if fw_dir.as_os_str().is_empty()
        || has_parent_dir_component(fw_dir)
        || verify_dir_no_reparse(fw_dir).is_err()
    {
        return Err(PromptError::Unavailable("colab_key_unavailable".into()));
    }
    for &tier in tiers {
        for folder in [
            format!("qwen4-abliterated-colab-{tier}-warm"),
            format!("qwen4-colab-{tier}-warm"),
        ] {
            let warm_dir = fw_dir.join(&folder);
            match fs::symlink_metadata(&warm_dir) {
                Ok(meta) => {
                    if is_reparse_or_symlink(&meta) || !meta.is_dir() {
                        return Err(PromptError::Unavailable("colab_key_invalid".into()));
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => return Err(PromptError::Unavailable("colab_key_unavailable".into())),
            }
            let key_path = warm_dir.join("api_key.txt");
            match regular_exists_no_follow(&key_path) {
                Ok(true) => {
                    let bytes = storage_read(&key_path, MAX_COLAB_KEY_BYTES)
                        .map_err(|_| PromptError::Unavailable("colab_key_invalid".into()))?;
                    let raw = std::str::from_utf8(&bytes)
                        .map_err(|_| PromptError::Unavailable("colab_key_invalid".into()))?;
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        return Err(PromptError::Unavailable("colab_key_invalid".into()));
                    }
                    let secret = SecretValue::new(trimmed)
                        .map_err(|_| PromptError::Unavailable("colab_key_invalid".into()))?;
                    return Ok(Some(secret));
                }
                Ok(false) => continue,
                Err(_) => return Err(PromptError::Unavailable("colab_key_invalid".into())),
            }
        }
    }
    Ok(None)
}
