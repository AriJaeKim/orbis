//! Standalone Zero-T3 Bootstrap & Migration Verifier.
//!
//! Evaluates a fail-closed readiness checklist before disabling T3 Code:
//!
//! 1. Native `fw-daemon` schedules migrated and verified.
//! 2. Native provider auth independent of `.t3/userdata` (`claude`, `codex`,
//!    `agy`, `bonsai`).
//! 3. Tailscale peer dispatch reachable.
//! 4. Desktop and phone UI surfaces connected to `fw-daemon` and detached from
//!    T3 Code.
//!
//! Unread probes remain `"unknown"` (never coerced to `0`, `false`, or ready)
//! and fail closed with exact machine- and human-readable blockers.
#![forbid(unsafe_code)]

mod provider_auth;
mod report;
mod schedules;
mod tailscale;
mod types;
mod ui;
mod validation;

#[cfg(test)]
mod tests;

pub use report::StandaloneCutoverReport;
pub use types::{
    BlockerKind, CheckId, CheckReport, CheckStatus, CutoverBlocker, CutoverPolicy, CutoverVerdict,
    DaemonSchedulesProbe, ProviderAuthProbe, StandaloneCutoverSnapshot, TailscaleDispatchProbe,
    TailscalePeerProbe, UiClientProbe, UiConnectivityProbe,
};
pub use validation::{
    format_optional_bool, format_optional_u64, format_optional_usize, references_t3_userdata,
};

/// Schema version emitted on [`StandaloneCutoverReport`].
pub const CUTOVER_SCHEMA_VERSION: u32 = 1;

/// Canonical string reported for any unread or incomplete probe value.
pub const UNKNOWN_VALUE: &str = "unknown";

/// Default providers that must have native auth independent of `.t3/userdata`.
pub const REQUIRED_PROVIDERS: [&str; 4] = ["claude", "codex", "agy", "bonsai"];

/// Default minimum number of verified dispatch-reachable Tailscale peers.
pub const DEFAULT_MIN_REACHABLE_PEERS: usize = 1;

/// Default maximum acceptable age (seconds) for a UI-to-daemon heartbeat.
pub const DEFAULT_MAX_UI_HEARTBEAT_AGE_SECS: u64 = 120;

/// Evaluates a [`StandaloneCutoverSnapshot`] against [`CutoverPolicy::default`].
#[must_use]
pub fn evaluate_standalone_cutover_default(
    snapshot: &StandaloneCutoverSnapshot,
) -> StandaloneCutoverReport {
    evaluate_standalone_cutover(snapshot, &CutoverPolicy::default())
}

/// Evaluates all four zero-T3 prerequisites fail-closed against `policy`.
#[must_use]
pub fn evaluate_standalone_cutover(
    snapshot: &StandaloneCutoverSnapshot,
    policy: &CutoverPolicy,
) -> StandaloneCutoverReport {
    let checks = vec![
        schedules::evaluate_daemon_schedules(&snapshot.schedules),
        provider_auth::evaluate_provider_auth(&snapshot.providers, policy),
        tailscale::evaluate_tailscale_dispatch(&snapshot.tailscale, policy),
        ui::evaluate_ui_connectivity(&snapshot.ui, policy),
    ];

    let mut blockers = Vec::new();
    let mut failed_check_count = 0usize;
    let mut passed_check_count = 0usize;
    let mut has_unknown_check = false;

    for check in &checks {
        match check.status {
            CheckStatus::Pass => passed_check_count += 1,
            CheckStatus::Fail => failed_check_count += 1,
            CheckStatus::Unknown => has_unknown_check = true,
        }
        blockers.extend(check.blockers.iter().cloned());
    }

    let unknown_probe_count = blockers
        .iter()
        .filter(|blocker| blocker.kind == BlockerKind::UnknownProbe)
        .count();

    let verdict = if failed_check_count > 0
        || blockers
            .iter()
            .any(|b| matches!(b.kind, BlockerKind::FailedCheck | BlockerKind::InvalidInput))
    {
        CutoverVerdict::Blocked
    } else if has_unknown_check || unknown_probe_count > 0 || !blockers.is_empty() {
        CutoverVerdict::Unknown
    } else {
        CutoverVerdict::Ready
    };

    let can_disable_t3 = verdict.can_disable_t3() && blockers.is_empty();

    StandaloneCutoverReport {
        schema_version: CUTOVER_SCHEMA_VERSION,
        verdict,
        can_disable_t3,
        checks,
        blockers,
        unknown_probe_count,
        failed_check_count,
        passed_check_count,
    }
}
