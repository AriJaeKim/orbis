//! Plain-English preflight formatter for `fleet-watch doctor` / `orbis doctor`.
//!
//! Renders crisp PASS / WARN / FAIL / INFO lines with human-readable summaries
//! and exact one-line fix hints, while preserving machine-readable reason tokens
//! and the `doctor: <outcome>` header expected by scripts and tests.

use crate::doctor::{Capabilities, Check, CheckState};
use crate::redact;
use fw_core::windows_host::{Arch, native_arch, process_arch};

fn badge(state: CheckState) -> &'static str {
    match state {
        CheckState::Ok => "PASS",
        CheckState::Warn => "WARN",
        CheckState::Blocked => "FAIL",
        CheckState::Unknown => "INFO",
    }
}

fn plain_summary(component: &str, reason: &str) -> &'static str {
    match (component, reason) {
        ("skill_dir", "skill_dir_present") => "Local data directory found.",
        ("skill_dir", "skill_dir_missing") => "Local data directory does not exist yet.",
        ("skill_dir", "skill_dir_unsafe") => "Local data directory path is unsafe or redirected.",
        ("config", "config_valid") => "config.json is valid.",
        ("config", "config_missing_defaults_apply") => "No config.json found; safe built-in defaults apply.",
        ("config", "config_missing") => "Specified config file does not exist.",
        ("config", "config_invalid_json") => "config.json has invalid JSON syntax.",
        ("config", "config_schema_invalid") => "config.json has invalid field types or values.",
        ("providers", "provider_auth_present") => "Configured provider environment variables are set.",
        ("providers", "no_providers_configured") => "No external API providers configured yet (zero-key demo and local modes work).",
        ("providers", "provider_auth_missing") => "One or more enabled API-key providers are missing their env var.",
        ("providers", "provider_registry_invalid") => "Provider registry in config.json has validation errors.",
        ("daemon", "ok") => "Daemon heartbeat and saved snapshot are fresh.",
        ("daemon", "status_missing") => "Daemon has not saved a status snapshot yet.",
        ("daemon", "snapshot_stale") => "Daemon status snapshot is stale.",
        ("daemon", "cli_unavailable") => "Provider CLI binary was not found on daemon PATH.",
        ("local_api", "local_api_healthy") => "Loopback HTTP API (/v1/health) responded 200 OK.",
        ("local_api", "local_api_not_configured") => "Loopback HTTP API descriptor not present (daemon not started with HTTP).",
        ("local_api", "local_api_http_disabled") => "Daemon is running with loopback HTTP API disabled.",
        ("local_api", "local_api_unreachable") => "Loopback HTTP API did not respond on 127.0.0.1.",
        ("state_dir", "state_dir_writable") => "Daemon state directory is writable.",
        ("state_dir", "state_dir_missing") => "Daemon state directory does not exist yet.",
        ("state_dir", "state_dir_not_writable") => "Current user cannot write to the daemon state directory.",
        ("binary", r) if r.ends_with("_found") => "Native binary is installed and executable.",
        ("binary", r) if r.ends_with("_missing_optional") => "Optional native binary is not installed.",
        ("binary", r) if r.ends_with("_missing") => "Required native binary is missing.",
        ("onboarding", "onboarding_not_configured") => "This computer hasn't been set up with `fleet-watch onboard` (optional).",
        ("onboarding", "onboarding_receiving") => "Selected linked computers may run read-only work here.",
        ("onboarding", "onboarding_not_receiving") => "Linked computers can't run work here.",
        ("onboarding", "onboarding_incomplete") => "The last setup change didn't finish. Linked computers can't run work here.",
        ("onboarding", "onboarding_policy_unavailable") => "The saved setup can't be read. Linked computers can't run work here.",
        ("context_precedence", "context_precedence_ok") => {
            "Clear-before-compact precedence and >= 40K headroom are satisfied."
        }
        ("context_precedence", "clear_compact_headroom_violated") => {
            "Clear limit does not precede compact backstop by >= 40,000 tokens."
        }
        ("context_precedence", "clear_compact_pct_inverted") => {
            "Clear percentage does not precede the compact percentage."
        }
        ("context_precedence", "clear_cannot_fire_t3_compact_no_schedule") => {
            "t3_compact is active without a schedule, blocking auto-clear."
        }
        ("context_precedence", "compact_backstop_ge_window") => {
            "Compact backstop meets or exceeds the model context window."
        }
        ("context_precedence", "handoff_snapshot_not_registered") => {
            "handoff_snapshot is enabled in config but missing from client hooks."
        }
        ("context_precedence", "compaction_without_verified_snapshot") => {
            "Compaction occurred with no verified snapshot in the prior 10 min."
        }
        ("context_precedence", "thread_over_clear_limit_no_receipt") => {
            "A thread stayed over the clear limit for 10+ min with no receipt."
        }
        ("context_precedence", "delegated_child_compacted_repeatedly") => {
            "A delegated child compacted 2 or more times."
        }
        ("context_precedence", "antigravity_native_limit_unknown") => {
            "Antigravity native limit is unknown; 40K headroom cannot be verified."
        }
        ("context_precedence", r) if r.contains("unreadable") || r.contains("unknown") => {
            "Native limit or token count is unreadable; reported as unknown."
        }
        _ => "See the reported status and reason code.",
    }
}

pub(crate) fn format_doctor_text(
    outcome: &str,
    checks: &[Check],
    capabilities: &Capabilities,
) -> String {
    let mut lines = vec![
        format!("doctor: {outcome}"),
        format!(
            "  architecture: {} process, {} machine",
            process_arch().as_str(),
            native_arch().map_or("unknown", Arch::as_str)
        ),
    ];
    for c in checks {
        let summary = plain_summary(c.component, &c.reason);
        lines.push(format!(
            "  {}  [{}] {}: {} — {}",
            badge(c.state),
            c.state.as_str(),
            c.component,
            c.reason,
            summary
        ));
        if matches!(c.state, CheckState::Warn | CheckState::Blocked) {
            if let Some(fix) = c.fix {
                lines.push(format!("        Fix: {fix}"));
            }
        }
    }
    lines.push("capabilities:".to_owned());
    lines.push(format!(
        "  [{}] saved_status: {}",
        capabilities.saved_status.state.as_str(),
        redact::scrub(&capabilities.saved_status.reason, None)
    ));
    lines.push(format!(
        "  [{}] native_mcp: {}",
        capabilities.native_mcp.state.as_str(),
        redact::scrub(&capabilities.native_mcp.reason, None)
    ));
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    #[test]
    fn unmapped_preflight_reasons_do_not_imply_success() {
        assert_eq!(super::plain_summary("unknown", "new_failure"),
            "See the reported status and reason code.");
    }
}
