//! Resolve provider identities at the boundary, including alternate CLI names.
use crate::ports::provider::provider_name_aliases;
use fw_core::managed_policy::{ManagedPolicy, read_system_managed_policy};

pub(crate) const DENIED: &str = "managed_provider_denied";
pub(crate) const MODE_DENIED: &str = "runtime_mode_ceiling_exceeded";
pub(crate) const UNAVAILABLE: &str = "managed_policy_unavailable";

pub(crate) trait ManagedPath {
    fn policy_path(&self) -> &std::path::Path;
}
pub(crate) fn load(
    config: Option<&impl ManagedPath>,
) -> Result<Option<ManagedPolicy>, fw_core::managed_policy::ManagedPolicyError> {
    match config {
        Some(cfg) => fw_core::managed_policy::read_managed_policy_file(cfg.policy_path()),
        None => read_system_managed_policy(),
    }
}

pub(crate) fn allows(policy: Option<&ManagedPolicy>, provider: &str) -> bool {
    let Some(policy) = policy else { return true };
    let id = provider.trim().to_ascii_lowercase();
    let aliases = provider_name_aliases(&id);
    // An allow-list must explicitly authorize the requested identity. A denial
    // also covers equivalent command names and named Codex API profiles.
    policy.is_provider_allowed(&id)
        && !policy
            .limits
            .denied_providers
            .iter()
            .flatten()
            .any(|denied| {
                denied.eq_ignore_ascii_case(&id)
                    || aliases.iter().any(|a| denied.eq_ignore_ascii_case(a))
                    || (fw_core::providers::codex_api_id(&id).is_some()
                        && provider_name_aliases("codex")
                            .iter()
                            .any(|a| denied.eq_ignore_ascii_case(a)))
            })
}

pub(crate) fn check(provider: &str) -> Result<(), (u16, &'static str)> {
    let policy = read_system_managed_policy().map_err(|_| (503, UNAVAILABLE))?;
    if allows(policy.as_ref(), provider) {
        Ok(())
    } else {
        Err((403, DENIED))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_provider_aliases_and_allow_list() {
        let policy = ManagedPolicy::parse(
            r#"{"schema_version":1,"organization":"Org",
            "limits":{"allowed_providers":["agy","codex"],"denied_providers":["gemini"]}}"#,
        )
        .unwrap();
        assert!(!allows(Some(&policy), "agy"));
        assert!(!allows(Some(&policy), "claude"));
        assert!(allows(Some(&policy), "codex"));
        assert!(allows(None, "agy"));
    }
}
