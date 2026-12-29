//! Doctor check for this computer's saved onboarding setup.
//!
//! Reads the private policy file only. The daemon decides what is really shared.
use super::{Check, CheckState};
use crate::{json_strict, path_safety};
use std::path::Path;

const MAX_POLICY_BYTES: usize = 1024 * 1024;

pub(super) fn check_onboarding(root: Option<&Path>) -> Check {
    let Some(root) = root else {
        return Check::new("onboarding", CheckState::Unknown, "skill_dir_missing");
    };
    let (reason, healthy) = saved_setup(root);
    if healthy {
        return Check::new("onboarding", CheckState::Ok, reason);
    }
    // Local work still runs, so an unusable setup is a warning, not a blocker.
    Check::new("onboarding", CheckState::Warn, reason)
        .fix("Run `fleet-watch onboard plan`, review it, then run `fleet-watch onboard apply`. Linked computers get no work from this one until then.")
}

fn saved_setup(root: &Path) -> (&'static str, bool) {
    let dir = root.join("daemon").join("onboarding");
    if matches!(dir.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
        return ("onboarding_not_configured", true);
    }
    // The folder exists only after an apply, so a missing or damaged file denies linked work.
    let policy = path_safety::read_bytes_safe(&dir.join("policy.json"), Some(root), MAX_POLICY_BYTES)
        .ok()
        .and_then(|bytes| json_strict::parse_strict(&bytes).ok())
        .filter(|policy| policy["schema_version"] == 1);
    match policy {
        None => ("onboarding_policy_unavailable", false),
        Some(policy) if !policy["pending"].is_null() => ("onboarding_incomplete", false),
        Some(policy) if policy["incoming"]["allow"] == true => ("onboarding_receiving", true),
        Some(_) => ("onboarding_not_receiving", true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn onboarding_setup_reports_each_saved_state() {
        let root = std::env::temp_dir().join(format!("fw-doctor-onboard-{}", std::process::id()));
        let dir = root.join("daemon/onboarding");
        std::fs::create_dir_all(root.join("daemon")).unwrap();
        assert_eq!(saved_setup(&root), ("onboarding_not_configured", true));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(saved_setup(&root), ("onboarding_policy_unavailable", false));
        for (text, expected) in [
            ("{", ("onboarding_policy_unavailable", false)),
            (r#"{"schema_version":2}"#, ("onboarding_policy_unavailable", false)),
            (r#"{"schema_version":1,"pending":{"stage":"projects"}}"#, ("onboarding_incomplete", false)),
            (r#"{"schema_version":1,"pending":null,"incoming":{"allow":true}}"#, ("onboarding_receiving", true)),
            (r#"{"schema_version":1,"pending":null,"incoming":{"allow":false}}"#, ("onboarding_not_receiving", true)),
        ] {
            std::fs::write(dir.join("policy.json"), text).unwrap();
            assert_eq!(saved_setup(&root), expected, "{text}");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }
}
