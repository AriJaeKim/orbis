pub(crate) use crate::ports::stream::*;

/// Minimum length of an inherited secret env value registered for exact-value stream scrubbing.
const MIN_EXACT_ENV_SECRET_LEN: usize = 8;

/// Collect sensitive environment values handed to a delegated child process so exact-value
/// streaming redaction catches opaque credentials even when split across chunks.
pub(super) fn collect_child_secret_values(
    provider: crate::runner::AgentProvider,
    plan_env: &std::collections::BTreeMap<String, String>,
) -> Vec<String> {
    let mut secrets = Vec::new();
    let mut consider = |key: &str, val: String| {
        if val.len() >= MIN_EXACT_ENV_SECRET_LEN && is_sensitive_upper_env_key(key) {
            secrets.push(val);
        }
    };
    for &key in super::env::provider_allowed_env_vars(provider) {
        if let Ok(val) = std::env::var(key) {
            consider(key, val);
        }
    }
    for (key, val) in plan_env {
        consider(key, val.clone());
    }
    secrets
}
