use std::collections::BTreeMap;
use std::fmt;

use super::{
    DEFAULT_MAX_UI_HEARTBEAT_AGE_SECS, DEFAULT_MIN_REACHABLE_PEERS, REQUIRED_PROVIDERS,
    UNKNOWN_VALUE,
};

/// Stable identifier for one prerequisite pillar in the cutover checklist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CheckId {
    DaemonSchedules,
    ProviderAuth,
    TailscaleDispatch,
    UiConnectivity,
}

impl CheckId {
    /// Stable snake_case name of this prerequisite check.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DaemonSchedules => "daemon_schedules",
            Self::ProviderAuth => "provider_auth",
            Self::TailscaleDispatch => "tailscale_dispatch",
            Self::UiConnectivity => "ui_connectivity",
        }
    }
}

impl fmt::Display for CheckId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Evaluation status for one check or sub-check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CheckStatus {
    Pass,
    Fail,
    Unknown,
}

impl CheckStatus {
    /// Canonical lowercase status label (`"pass"`, `"fail"`, or `"unknown"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Unknown => "unknown",
        }
    }
}

impl fmt::Display for CheckStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Overall fail-closed verdict for turning off T3 Code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CutoverVerdict {
    /// All prerequisites passed with zero blockers and zero unread probes.
    Ready,
    /// One or more prerequisites definitively failed or had invalid telemetry.
    Blocked,
    /// No definitive failure was observed, but one or more probes are unread.
    Unknown,
}

impl CutoverVerdict {
    /// Canonical lowercase verdict label (`"ready"`, `"blocked"`, or `"unknown"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Blocked => "blocked",
            Self::Unknown => "unknown",
        }
    }

    /// Returns `true` only when every prerequisite is verified and T3 Code may
    /// safely be turned off.
    #[must_use]
    pub const fn can_disable_t3(self) -> bool {
        matches!(self, Self::Ready)
    }
}

impl fmt::Display for CutoverVerdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Classification of why a blocker prevents standalone cutover.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlockerKind {
    FailedCheck,
    UnknownProbe,
    InvalidInput,
}

impl BlockerKind {
    /// Canonical lowercase blocker kind label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FailedCheck => "failed",
            Self::UnknownProbe => UNKNOWN_VALUE,
            Self::InvalidInput => "invalid_input",
        }
    }
}

impl fmt::Display for BlockerKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Policy thresholds for evaluating standalone zero-T3 readiness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CutoverPolicy {
    pub required_providers: Vec<String>,
    pub min_reachable_peers: usize,
    pub require_desktop_ui: bool,
    pub require_phone_ui: bool,
    pub max_ui_heartbeat_age_secs: Option<u64>,
}

impl Default for CutoverPolicy {
    fn default() -> Self {
        Self {
            required_providers: REQUIRED_PROVIDERS
                .iter()
                .map(|provider| (*provider).to_string())
                .collect(),
            min_reachable_peers: DEFAULT_MIN_REACHABLE_PEERS,
            require_desktop_ui: true,
            require_phone_ui: true,
            max_ui_heartbeat_age_secs: Some(DEFAULT_MAX_UI_HEARTBEAT_AGE_SECS),
        }
    }
}

/// Probe data for prerequisite (a): native `fw-daemon` schedules migrated and verified.
///
/// Unread probe fields must remain `None` (never defaulted to `0` or `false`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DaemonSchedulesProbe {
    pub daemon_reachable: Option<bool>,
    pub native_scheduler_enabled: Option<bool>,
    pub legacy_t3_schedule_count: Option<usize>,
    pub native_migrated_count: Option<usize>,
    pub verified_schedule_count: Option<usize>,
    pub unmigrated_schedule_ids: Vec<String>,
    pub unverified_schedule_ids: Vec<String>,
}

/// Probe data for one provider under prerequisite (b): native auth independent
/// of `.t3/userdata`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderAuthProbe {
    pub provider_id: String,
    pub native_auth_ok: Option<bool>,
    pub auth_source_path: Option<String>,
    pub uses_t3_userdata: Option<bool>,
    pub inspected_paths: Vec<String>,
}

/// Probe data for one Tailscale peer under prerequisite (c).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailscalePeerProbe {
    pub peer_id: String,
    pub required: bool,
    pub tailscale_reachable: Option<bool>,
    pub dispatch_reachable: Option<bool>,
    pub latency_ms: Option<u64>,
}

/// Probe data for prerequisite (c): Tailscale peer dispatch reachability.
///
/// Leave `peers` as `None` when peer discovery was not probed; use `Some(vec![])`
/// only when a real probe ran and observed zero peers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TailscaleDispatchProbe {
    pub tailscale_up: Option<bool>,
    pub local_tailnet_ip: Option<String>,
    pub peers: Option<Vec<TailscalePeerProbe>>,
}

/// Probe data for one UI surface (desktop or phone) under prerequisite (d).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UiClientProbe {
    pub connected_to_daemon: Option<bool>,
    pub still_bound_to_t3: Option<bool>,
    pub active_sessions: Option<usize>,
    pub last_heartbeat_age_secs: Option<u64>,
}

/// Probe data for prerequisite (d): desktop and phone UI connectivity to `fw-daemon`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UiConnectivityProbe {
    pub desktop: Option<UiClientProbe>,
    pub phone: Option<UiClientProbe>,
}

/// Complete set of probe readings collected for a standalone cutover check.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StandaloneCutoverSnapshot {
    pub schedules: DaemonSchedulesProbe,
    pub providers: Vec<ProviderAuthProbe>,
    pub tailscale: TailscaleDispatchProbe,
    pub ui: UiConnectivityProbe,
}

/// One exact blocker preventing T3 Code from being turned off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CutoverBlocker {
    pub check: CheckId,
    pub code: &'static str,
    pub kind: BlockerKind,
    pub subject: Option<String>,
    pub message: String,
}

/// Evaluation outcome for one prerequisite pillar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckReport {
    pub id: CheckId,
    pub status: CheckStatus,
    pub summary: String,
    pub metrics: BTreeMap<String, String>,
    pub blockers: Vec<CutoverBlocker>,
}
