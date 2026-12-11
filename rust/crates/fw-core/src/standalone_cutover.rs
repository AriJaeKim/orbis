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

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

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

/// Full fail-closed readiness report for standalone zero-T3 cutover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandaloneCutoverReport {
    pub schema_version: u32,
    pub verdict: CutoverVerdict,
    pub can_disable_t3: bool,
    pub checks: Vec<CheckReport>,
    pub blockers: Vec<CutoverBlocker>,
    pub unknown_probe_count: usize,
    pub failed_check_count: usize,
    pub passed_check_count: usize,
}

impl StandaloneCutoverReport {
    /// Returns `true` only when every prerequisite passed with zero blockers
    /// and zero unread probes.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.can_disable_t3
            && self.verdict == CutoverVerdict::Ready
            && self.blockers.is_empty()
            && self.unknown_probe_count == 0
            && self.failed_check_count == 0
            && self.passed_check_count == self.checks.len()
    }

    /// Looks up one prerequisite check report by [`CheckId`].
    #[must_use]
    pub fn check(&self, id: CheckId) -> Option<&CheckReport> {
        self.checks.iter().find(|check| check.id == id)
    }

    /// Returns all blockers belonging to the given [`CheckId`].
    #[must_use]
    pub fn blockers_for(&self, id: CheckId) -> Vec<&CutoverBlocker> {
        self.blockers
            .iter()
            .filter(|blocker| blocker.check == id)
            .collect()
    }

    /// Renders a deterministic, human-readable readiness checklist.
    #[must_use]
    pub fn render_checklist(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "Standalone Zero-T3 Cutover: verdict={} can_disable_t3={} passed={}/{} failed={} unknown_probes={}\n",
            self.verdict,
            self.can_disable_t3,
            self.passed_check_count,
            self.checks.len(),
            self.failed_check_count,
            self.unknown_probe_count
        ));
        for check in &self.checks {
            out.push_str(&format!(
                "- [{}] {}: {}\n",
                check.status, check.id, check.summary
            ));
            for (key, value) in &check.metrics {
                out.push_str(&format!("    {key}={value}\n"));
            }
            for blocker in &check.blockers {
                match &blocker.subject {
                    Some(subject) => out.push_str(&format!(
                        "    blocker[{}|{}|{}]: {}\n",
                        blocker.kind, blocker.code, subject, blocker.message
                    )),
                    None => out.push_str(&format!(
                        "    blocker[{}|{}]: {}\n",
                        blocker.kind, blocker.code, blocker.message
                    )),
                }
            }
        }
        out
    }

    /// Serializes this report to deterministic JSON using pure `std` Rust.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut out = String::new();
        out.push('{');
        out.push_str(&format!("\"schema_version\":{},", self.schema_version));
        out.push_str("\"verdict\":");
        push_json_str(&mut out, self.verdict.as_str());
        out.push_str(&format!(",\"can_disable_t3\":{},", self.can_disable_t3));
        out.push_str(&format!(
            "\"unknown_probe_count\":{},\"failed_check_count\":{},\"passed_check_count\":{},",
            self.unknown_probe_count, self.failed_check_count, self.passed_check_count
        ));
        out.push_str("\"checks\":[");
        for (idx, check) in self.checks.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            out.push('{');
            out.push_str("\"id\":");
            push_json_str(&mut out, check.id.as_str());
            out.push_str(",\"status\":");
            push_json_str(&mut out, check.status.as_str());
            out.push_str(",\"summary\":");
            push_json_str(&mut out, &check.summary);
            out.push_str(",\"metrics\":{");
            for (m_idx, (k, v)) in check.metrics.iter().enumerate() {
                if m_idx > 0 {
                    out.push(',');
                }
                push_json_str(&mut out, k);
                out.push(':');
                push_json_str(&mut out, v);
            }
            out.push_str("},\"blockers\":[");
            push_blockers_json(&mut out, &check.blockers);
            out.push_str("]}");
        }
        out.push_str("],\"blockers\":[");
        push_blockers_json(&mut out, &self.blockers);
        out.push_str("]}");
        out
    }
}

/// Formats an optional boolean probe value without coercing `None` to `"false"`.
#[must_use]
pub const fn format_optional_bool(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "true",
        Some(false) => "false",
        None => UNKNOWN_VALUE,
    }
}

/// Formats an optional `usize` probe value without coercing `None` to `"0"`.
#[must_use]
pub fn format_optional_usize(value: Option<usize>) -> String {
    match value {
        Some(n) => n.to_string(),
        None => UNKNOWN_VALUE.to_string(),
    }
}

/// Formats an optional `u64` probe value without coercing `None` to `"0"`.
#[must_use]
pub fn format_optional_u64(value: Option<u64>) -> String {
    match value {
        Some(n) => n.to_string(),
        None => UNKNOWN_VALUE.to_string(),
    }
}

/// Returns `true` if `path` references a `.t3/userdata` segment sequence under
/// POSIX or Windows separators, case-insensitively, either directly or after
/// collapsing `..` path traversal segments.
#[must_use]
pub fn references_t3_userdata(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return false;
    }

    let mut raw_segments: Vec<String> = Vec::new();
    for (idx, part) in trimmed.split(['/', '\\']).enumerate() {
        if part.is_empty() || part == "." {
            continue;
        }
        let lower = part.to_ascii_lowercase();
        if idx == 0 {
            let bytes = lower.as_bytes();
            if bytes.len() > 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                raw_segments.push(lower[..2].to_string());
                let rest = &lower[2..];
                if !rest.is_empty() && rest != "." {
                    raw_segments.push(rest.to_string());
                }
                continue;
            }
        }
        raw_segments.push(lower);
    }

    if has_t3_userdata_pair(&raw_segments) {
        return true;
    }

    let mut collapsed: Vec<String> = Vec::with_capacity(raw_segments.len());
    for seg in raw_segments {
        if seg == ".." {
            if let Some(last) = collapsed.last()
                && last != ".."
                && !is_windows_drive_segment(last)
            {
                collapsed.pop();
            } else {
                collapsed.push(seg);
            }
        } else {
            collapsed.push(seg);
        }
    }

    has_t3_userdata_pair(&collapsed)
}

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
        evaluate_daemon_schedules(&snapshot.schedules),
        evaluate_provider_auth(&snapshot.providers, policy),
        evaluate_tailscale_dispatch(&snapshot.tailscale, policy),
        evaluate_ui_connectivity(&snapshot.ui, policy),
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

fn evaluate_daemon_schedules(probe: &DaemonSchedulesProbe) -> CheckReport {
    let mut blockers = Vec::new();
    let mut metrics = BTreeMap::new();

    metrics.insert(
        "daemon_reachable".to_string(),
        format_optional_bool(probe.daemon_reachable).to_string(),
    );
    metrics.insert(
        "native_scheduler_enabled".to_string(),
        format_optional_bool(probe.native_scheduler_enabled).to_string(),
    );
    metrics.insert(
        "legacy_t3_schedules".to_string(),
        format_optional_usize(probe.legacy_t3_schedule_count),
    );
    metrics.insert(
        "native_migrated_schedules".to_string(),
        format_optional_usize(probe.native_migrated_count),
    );
    metrics.insert(
        "verified_schedules".to_string(),
        format_optional_usize(probe.verified_schedule_count),
    );

    match probe.daemon_reachable {
        Some(true) => {}
        Some(false) => blockers.push(blocker(
            CheckId::DaemonSchedules,
            "daemon_unreachable",
            BlockerKind::FailedCheck,
            None,
            "fw-daemon is unreachable; native schedules cannot be verified".to_string(),
        )),
        None => blockers.push(blocker(
            CheckId::DaemonSchedules,
            "daemon_reachable_unknown",
            BlockerKind::UnknownProbe,
            None,
            "fw-daemon reachability probe is unknown".to_string(),
        )),
    }

    match probe.native_scheduler_enabled {
        Some(true) => {}
        Some(false) => blockers.push(blocker(
            CheckId::DaemonSchedules,
            "native_scheduler_disabled",
            BlockerKind::FailedCheck,
            None,
            "fw-daemon native scheduler is disabled".to_string(),
        )),
        None => blockers.push(blocker(
            CheckId::DaemonSchedules,
            "native_scheduler_enabled_unknown",
            BlockerKind::UnknownProbe,
            None,
            "fw-daemon native scheduler enabled state is unknown".to_string(),
        )),
    }

    if probe.legacy_t3_schedule_count.is_none() {
        blockers.push(blocker(
            CheckId::DaemonSchedules,
            "legacy_schedule_count_unknown",
            BlockerKind::UnknownProbe,
            None,
            "legacy T3 schedule count probe is unknown".to_string(),
        ));
    }
    if probe.native_migrated_count.is_none() {
        blockers.push(blocker(
            CheckId::DaemonSchedules,
            "native_migrated_count_unknown",
            BlockerKind::UnknownProbe,
            None,
            "native migrated schedule count probe is unknown".to_string(),
        ));
    }
    if probe.verified_schedule_count.is_none() {
        blockers.push(blocker(
            CheckId::DaemonSchedules,
            "verified_schedule_count_unknown",
            BlockerKind::UnknownProbe,
            None,
            "verified native schedule count probe is unknown".to_string(),
        ));
    }

    if let (Some(legacy), Some(migrated)) =
        (probe.legacy_t3_schedule_count, probe.native_migrated_count)
        && migrated < legacy
    {
        blockers.push(blocker(
            CheckId::DaemonSchedules,
            "schedules_not_fully_migrated",
            BlockerKind::FailedCheck,
            None,
            format!("only {migrated} of {legacy} legacy T3 schedules are migrated into fw-daemon"),
        ));
    }

    if let (Some(migrated), Some(verified)) =
        (probe.native_migrated_count, probe.verified_schedule_count)
        && verified > migrated
    {
        blockers.push(blocker(
            CheckId::DaemonSchedules,
            "verified_exceeds_migrated",
            BlockerKind::InvalidInput,
            None,
            format!(
                "inconsistent schedule telemetry: verified_schedules ({verified}) exceeds native_migrated_schedules ({migrated})"
            ),
        ));
    }

    if let (Some(legacy), Some(verified)) = (
        probe.legacy_t3_schedule_count,
        probe.verified_schedule_count,
    ) && verified < legacy
    {
        blockers.push(blocker(
            CheckId::DaemonSchedules,
            "schedules_not_fully_verified",
            BlockerKind::FailedCheck,
            None,
            format!("only {verified} of {legacy} migrated schedules are verified in fw-daemon"),
        ));
    }

    let (unmigrated_valid, unmigrated_invalid) =
        partition_schedule_ids(&probe.unmigrated_schedule_ids);
    if unmigrated_invalid > 0 {
        blockers.push(blocker(
            CheckId::DaemonSchedules,
            "invalid_unmigrated_schedule_id",
            BlockerKind::InvalidInput,
            None,
            format!(
                "unmigrated_schedule_ids contains {unmigrated_invalid} empty or control-char entries"
            ),
        ));
    }
    if !unmigrated_valid.is_empty() {
        let joined = join_btree_set(&unmigrated_valid);
        blockers.push(blocker(
            CheckId::DaemonSchedules,
            "unmigrated_schedules_remaining",
            BlockerKind::FailedCheck,
            None,
            format!("legacy T3 schedules still unmigrated: {joined}"),
        ));
    }

    let (unverified_valid, unverified_invalid) =
        partition_schedule_ids(&probe.unverified_schedule_ids);
    if unverified_invalid > 0 {
        blockers.push(blocker(
            CheckId::DaemonSchedules,
            "invalid_unverified_schedule_id",
            BlockerKind::InvalidInput,
            None,
            format!(
                "unverified_schedule_ids contains {unverified_invalid} empty or control-char entries"
            ),
        ));
    }
    if !unverified_valid.is_empty() {
        let joined = join_btree_set(&unverified_valid);
        blockers.push(blocker(
            CheckId::DaemonSchedules,
            "unverified_schedules_remaining",
            BlockerKind::FailedCheck,
            None,
            format!("native fw-daemon schedules still unverified: {joined}"),
        ));
    }

    let unmigrated_metric = if !probe.unmigrated_schedule_ids.is_empty() {
        probe.unmigrated_schedule_ids.len().to_string()
    } else if probe.legacy_t3_schedule_count.is_some() && probe.native_migrated_count.is_some() {
        "0".to_string()
    } else {
        UNKNOWN_VALUE.to_string()
    };
    metrics.insert("unmigrated_schedule_ids".to_string(), unmigrated_metric);

    let unverified_metric = if !probe.unverified_schedule_ids.is_empty() {
        probe.unverified_schedule_ids.len().to_string()
    } else if probe.verified_schedule_count.is_some() {
        "0".to_string()
    } else {
        UNKNOWN_VALUE.to_string()
    };
    metrics.insert("unverified_schedule_ids".to_string(), unverified_metric);

    let status = status_from_blockers(&blockers);
    let summary = match status {
        CheckStatus::Pass => format!(
            "fw-daemon native scheduler active; {}/{} schedules migrated and verified",
            format_optional_usize(probe.verified_schedule_count),
            format_optional_usize(probe.legacy_t3_schedule_count),
        ),
        CheckStatus::Fail => format!(
            "fw-daemon schedule migration blocked ({} blocker(s))",
            blockers.len()
        ),
        CheckStatus::Unknown => format!(
            "fw-daemon schedule migration status unknown ({} unread probe(s))",
            blockers.len()
        ),
    };

    CheckReport {
        id: CheckId::DaemonSchedules,
        status,
        summary,
        metrics,
        blockers,
    }
}

fn evaluate_provider_auth(probes: &[ProviderAuthProbe], policy: &CutoverPolicy) -> CheckReport {
    let mut blockers = Vec::new();
    let mut metrics = BTreeMap::new();

    let mut required_providers = BTreeSet::new();
    if policy.required_providers.is_empty() {
        blockers.push(blocker(
            CheckId::ProviderAuth,
            "empty_required_providers",
            BlockerKind::InvalidInput,
            None,
            "cutover policy must require at least one native provider".to_string(),
        ));
    } else {
        for raw in &policy.required_providers {
            match normalize_identifier(raw) {
                Some(norm) => {
                    if !required_providers.insert(norm.clone()) {
                        blockers.push(blocker(
                            CheckId::ProviderAuth,
                            "duplicate_required_provider",
                            BlockerKind::InvalidInput,
                            Some(norm.clone()),
                            format!("duplicate required provider '{norm}' in cutover policy"),
                        ));
                    }
                }
                None => blockers.push(blocker(
                    CheckId::ProviderAuth,
                    "invalid_required_provider",
                    BlockerKind::InvalidInput,
                    None,
                    "cutover policy contains an empty or control-char provider id".to_string(),
                )),
            }
        }
    }

    let mut probe_map: BTreeMap<String, &ProviderAuthProbe> = BTreeMap::new();
    let mut duplicate_probed: BTreeSet<String> = BTreeSet::new();
    for probe in probes {
        match normalize_identifier(&probe.provider_id) {
            Some(norm) => {
                if probe_map.insert(norm.clone(), probe).is_some() {
                    duplicate_probed.insert(norm);
                }
            }
            None => blockers.push(blocker(
                CheckId::ProviderAuth,
                "invalid_provider_id",
                BlockerKind::InvalidInput,
                None,
                "provider auth probe has an empty, whitespace, or control-char provider_id"
                    .to_string(),
            )),
        }
    }
    for dup in &duplicate_probed {
        blockers.push(blocker(
            CheckId::ProviderAuth,
            "duplicate_provider_probe",
            BlockerKind::InvalidInput,
            Some(dup.clone()),
            format!("duplicate provider auth probes received for '{dup}'"),
        ));
    }

    let mut all_providers = required_providers.clone();
    for key in probe_map.keys() {
        all_providers.insert(key.clone());
    }

    let mut passed_providers = 0usize;
    let mut unknown_providers = 0usize;

    for provider_id in &all_providers {
        if duplicate_probed.contains(provider_id) {
            metrics.insert(
                format!("provider.{provider_id}.status"),
                CheckStatus::Fail.as_str().to_string(),
            );
            metrics.insert(
                format!("provider.{provider_id}.native_auth_ok"),
                UNKNOWN_VALUE.to_string(),
            );
            metrics.insert(
                format!("provider.{provider_id}.t3_independent"),
                UNKNOWN_VALUE.to_string(),
            );
            metrics.insert(
                format!("provider.{provider_id}.auth_source_path"),
                UNKNOWN_VALUE.to_string(),
            );
            continue;
        }

        let Some(probe) = probe_map.get(provider_id) else {
            unknown_providers += 1;
            blockers.push(blocker(
                CheckId::ProviderAuth,
                "provider_probe_missing",
                BlockerKind::UnknownProbe,
                Some(provider_id.clone()),
                format!(
                    "native auth probe for required provider '{provider_id}' is unknown (not collected)"
                ),
            ));
            metrics.insert(
                format!("provider.{provider_id}.status"),
                CheckStatus::Unknown.as_str().to_string(),
            );
            metrics.insert(
                format!("provider.{provider_id}.native_auth_ok"),
                UNKNOWN_VALUE.to_string(),
            );
            metrics.insert(
                format!("provider.{provider_id}.t3_independent"),
                UNKNOWN_VALUE.to_string(),
            );
            metrics.insert(
                format!("provider.{provider_id}.auth_source_path"),
                UNKNOWN_VALUE.to_string(),
            );
            continue;
        };

        let mut provider_blockers = Vec::new();
        let mut t3_dependency_detected = false;
        let mut invalid_path_detected = false;
        let mut valid_clean_auth_path = false;

        match probe.native_auth_ok {
            Some(true) => {}
            Some(false) => provider_blockers.push(blocker(
                CheckId::ProviderAuth,
                "provider_native_auth_failed",
                BlockerKind::FailedCheck,
                Some(provider_id.clone()),
                format!("provider '{provider_id}' failed native authentication"),
            )),
            None => provider_blockers.push(blocker(
                CheckId::ProviderAuth,
                "provider_native_auth_unknown",
                BlockerKind::UnknownProbe,
                Some(provider_id.clone()),
                format!("provider '{provider_id}' native authentication status is unknown"),
            )),
        }

        let auth_path_metric = match &probe.auth_source_path {
            Some(path) => {
                if !is_valid_path_text(path) {
                    invalid_path_detected = true;
                    provider_blockers.push(blocker(
                        CheckId::ProviderAuth,
                        "provider_auth_path_invalid",
                        BlockerKind::InvalidInput,
                        Some(provider_id.clone()),
                        format!(
                            "provider '{provider_id}' reported an empty or control-char auth_source_path"
                        ),
                    ));
                    UNKNOWN_VALUE.to_string()
                } else {
                    let trimmed = path.trim();
                    if references_t3_userdata(trimmed) {
                        t3_dependency_detected = true;
                        provider_blockers.push(blocker(
                            CheckId::ProviderAuth,
                            "provider_auth_depends_on_t3_userdata",
                            BlockerKind::FailedCheck,
                            Some(provider_id.clone()),
                            format!(
                                "provider '{provider_id}' auth_source_path still depends on .t3/userdata: {trimmed}"
                            ),
                        ));
                    } else {
                        valid_clean_auth_path = true;
                    }
                    trimmed.to_string()
                }
            }
            None => UNKNOWN_VALUE.to_string(),
        };

        for inspected in &probe.inspected_paths {
            if !is_valid_path_text(inspected) {
                invalid_path_detected = true;
                provider_blockers.push(blocker(
                    CheckId::ProviderAuth,
                    "provider_inspected_path_invalid",
                    BlockerKind::InvalidInput,
                    Some(provider_id.clone()),
                    format!(
                        "provider '{provider_id}' reported an empty or control-char inspected path"
                    ),
                ));
            } else {
                let trimmed = inspected.trim();
                if references_t3_userdata(trimmed) {
                    t3_dependency_detected = true;
                    provider_blockers.push(blocker(
                        CheckId::ProviderAuth,
                        "provider_inspected_path_depends_on_t3_userdata",
                        BlockerKind::FailedCheck,
                        Some(provider_id.clone()),
                        format!(
                            "provider '{provider_id}' still references .t3/userdata at {trimmed}"
                        ),
                    ));
                }
            }
        }

        if probe.uses_t3_userdata == Some(true) {
            t3_dependency_detected = true;
            provider_blockers.push(blocker(
                CheckId::ProviderAuth,
                "provider_uses_t3_userdata",
                BlockerKind::FailedCheck,
                Some(provider_id.clone()),
                format!("provider '{provider_id}' is still flagged as depending on .t3/userdata"),
            ));
        }

        let t3_independent_metric = if t3_dependency_detected {
            "false"
        } else if invalid_path_detected {
            UNKNOWN_VALUE
        } else if probe.uses_t3_userdata == Some(false) || valid_clean_auth_path {
            "true"
        } else {
            provider_blockers.push(blocker(
                CheckId::ProviderAuth,
                "provider_t3_independence_unknown",
                BlockerKind::UnknownProbe,
                Some(provider_id.clone()),
                format!("provider '{provider_id}' independence from .t3/userdata is unknown"),
            ));
            UNKNOWN_VALUE
        };

        let provider_status = status_from_blockers(&provider_blockers);
        match provider_status {
            CheckStatus::Pass => passed_providers += 1,
            CheckStatus::Unknown => unknown_providers += 1,
            CheckStatus::Fail => {}
        }

        metrics.insert(
            format!("provider.{provider_id}.status"),
            provider_status.as_str().to_string(),
        );
        metrics.insert(
            format!("provider.{provider_id}.native_auth_ok"),
            format_optional_bool(probe.native_auth_ok).to_string(),
        );
        metrics.insert(
            format!("provider.{provider_id}.t3_independent"),
            t3_independent_metric.to_string(),
        );
        metrics.insert(
            format!("provider.{provider_id}.auth_source_path"),
            auth_path_metric,
        );

        blockers.extend(provider_blockers);
    }

    metrics.insert(
        "required_providers".to_string(),
        required_providers.len().to_string(),
    );
    metrics.insert(
        "evaluated_providers".to_string(),
        all_providers.len().to_string(),
    );
    metrics.insert(
        "verified_providers".to_string(),
        if unknown_providers > 0 || !duplicate_probed.is_empty() {
            UNKNOWN_VALUE.to_string()
        } else {
            passed_providers.to_string()
        },
    );
    metrics.insert(
        "unknown_providers".to_string(),
        unknown_providers.to_string(),
    );

    let status = status_from_blockers(&blockers);
    let summary = match status {
        CheckStatus::Pass => format!(
            "all {} providers verified with native auth independent of .t3/userdata",
            all_providers.len()
        ),
        CheckStatus::Fail => format!(
            "native provider auth independence blocked ({} blocker(s))",
            blockers.len()
        ),
        CheckStatus::Unknown => format!(
            "native provider auth independence unknown ({unknown_providers} provider probe(s) unread)"
        ),
    };

    CheckReport {
        id: CheckId::ProviderAuth,
        status,
        summary,
        metrics,
        blockers,
    }
}

fn evaluate_tailscale_dispatch(
    probe: &TailscaleDispatchProbe,
    policy: &CutoverPolicy,
) -> CheckReport {
    let mut blockers = Vec::new();
    let mut metrics = BTreeMap::new();

    metrics.insert(
        "tailscale_up".to_string(),
        format_optional_bool(probe.tailscale_up).to_string(),
    );
    metrics.insert(
        "min_reachable_peers".to_string(),
        policy.min_reachable_peers.to_string(),
    );

    if policy.min_reachable_peers == 0 {
        blockers.push(blocker(
            CheckId::TailscaleDispatch,
            "invalid_min_reachable_peers",
            BlockerKind::InvalidInput,
            None,
            "cutover policy must require at least 1 reachable Tailscale peer".to_string(),
        ));
    }

    match &probe.local_tailnet_ip {
        Some(ip) => {
            if is_valid_identifier(ip) {
                metrics.insert("local_tailnet_ip".to_string(), ip.clone());
            } else {
                metrics.insert("local_tailnet_ip".to_string(), UNKNOWN_VALUE.to_string());
                blockers.push(blocker(
                    CheckId::TailscaleDispatch,
                    "invalid_local_tailnet_ip",
                    BlockerKind::InvalidInput,
                    None,
                    "local_tailnet_ip is empty or contains whitespace/control characters"
                        .to_string(),
                ));
            }
        }
        None => {
            metrics.insert("local_tailnet_ip".to_string(), UNKNOWN_VALUE.to_string());
        }
    }

    match probe.tailscale_up {
        Some(true) => {}
        Some(false) => blockers.push(blocker(
            CheckId::TailscaleDispatch,
            "tailscale_down",
            BlockerKind::FailedCheck,
            None,
            "local Tailscale daemon is down".to_string(),
        )),
        None => blockers.push(blocker(
            CheckId::TailscaleDispatch,
            "tailscale_up_unknown",
            BlockerKind::UnknownProbe,
            None,
            "local Tailscale status probe is unknown".to_string(),
        )),
    }

    let mut summary_verified_reachable: Option<(usize, usize)> = None;
    match &probe.peers {
        None => {
            metrics.insert("total_peers".to_string(), UNKNOWN_VALUE.to_string());
            metrics.insert("reachable_peers".to_string(), UNKNOWN_VALUE.to_string());
            blockers.push(blocker(
                CheckId::TailscaleDispatch,
                "tailscale_peers_probe_unknown",
                BlockerKind::UnknownProbe,
                None,
                "Tailscale peer dispatch probe is unknown (not collected)".to_string(),
            ));
        }
        Some(peers) => {
            metrics.insert("total_peers".to_string(), peers.len().to_string());
            let mut seen_peers = BTreeSet::new();
            let mut verified_reachable = 0usize;
            let mut unprobed_peers = 0usize;
            let mut invalid_peer_entries = 0usize;

            for peer in peers {
                if !is_valid_identifier(&peer.peer_id) {
                    invalid_peer_entries += 1;
                    blockers.push(blocker(
                        CheckId::TailscaleDispatch,
                        "invalid_peer_id",
                        BlockerKind::InvalidInput,
                        None,
                        "Tailscale peer probe has an empty, whitespace, or control-char peer_id"
                            .to_string(),
                    ));
                    continue;
                }

                let peer_key = peer.peer_id.to_ascii_lowercase();
                if !seen_peers.insert(peer_key) {
                    invalid_peer_entries += 1;
                    blockers.push(blocker(
                        CheckId::TailscaleDispatch,
                        "duplicate_peer_probe",
                        BlockerKind::InvalidInput,
                        Some(peer.peer_id.clone()),
                        format!("duplicate Tailscale peer probe for '{}'", peer.peer_id),
                    ));
                    continue;
                }

                metrics.insert(
                    format!("peer.{}.tailscale_reachable", peer.peer_id),
                    format_optional_bool(peer.tailscale_reachable).to_string(),
                );
                metrics.insert(
                    format!("peer.{}.dispatch_reachable", peer.peer_id),
                    format_optional_bool(peer.dispatch_reachable).to_string(),
                );
                metrics.insert(
                    format!("peer.{}.latency_ms", peer.peer_id),
                    format_optional_u64(peer.latency_ms),
                );

                let ts_known_false = peer.tailscale_reachable == Some(false);
                let disp_known_false = peer.dispatch_reachable == Some(false);
                let any_unknown =
                    peer.tailscale_reachable.is_none() || peer.dispatch_reachable.is_none();

                if peer.tailscale_reachable == Some(true) && peer.dispatch_reachable == Some(true) {
                    verified_reachable += 1;
                } else if !ts_known_false && !disp_known_false && any_unknown {
                    unprobed_peers += 1;
                }

                if peer.required {
                    match peer.tailscale_reachable {
                        Some(true) => {}
                        Some(false) => blockers.push(blocker(
                            CheckId::TailscaleDispatch,
                            "required_peer_tailscale_unreachable",
                            BlockerKind::FailedCheck,
                            Some(peer.peer_id.clone()),
                            format!(
                                "required Tailscale peer '{}' is unreachable over Tailscale",
                                peer.peer_id
                            ),
                        )),
                        None => blockers.push(blocker(
                            CheckId::TailscaleDispatch,
                            "required_peer_tailscale_unknown",
                            BlockerKind::UnknownProbe,
                            Some(peer.peer_id.clone()),
                            format!(
                                "required Tailscale peer '{}' reachability probe is unknown",
                                peer.peer_id
                            ),
                        )),
                    }

                    match peer.dispatch_reachable {
                        Some(true) => {}
                        Some(false) => blockers.push(blocker(
                            CheckId::TailscaleDispatch,
                            "required_peer_dispatch_unreachable",
                            BlockerKind::FailedCheck,
                            Some(peer.peer_id.clone()),
                            format!(
                                "required Tailscale peer '{}' dispatch endpoint is unreachable",
                                peer.peer_id
                            ),
                        )),
                        None => blockers.push(blocker(
                            CheckId::TailscaleDispatch,
                            "required_peer_dispatch_unknown",
                            BlockerKind::UnknownProbe,
                            Some(peer.peer_id.clone()),
                            format!(
                                "required Tailscale peer '{}' dispatch probe is unknown",
                                peer.peer_id
                            ),
                        )),
                    }
                }
            }

            let reachable_metric = if unprobed_peers > 0 || invalid_peer_entries > 0 {
                UNKNOWN_VALUE.to_string()
            } else {
                verified_reachable.to_string()
            };
            metrics.insert("reachable_peers".to_string(), reachable_metric);

            if policy.min_reachable_peers > 0 && verified_reachable < policy.min_reachable_peers {
                if verified_reachable.saturating_add(unprobed_peers) >= policy.min_reachable_peers {
                    blockers.push(blocker(
                        CheckId::TailscaleDispatch,
                        "tailscale_reachable_peers_unknown",
                        BlockerKind::UnknownProbe,
                        None,
                        format!(
                            "Tailscale peer dispatch reachability is unknown ({unprobed_peers} unprobed peer(s); need at least {})",
                            policy.min_reachable_peers
                        ),
                    ));
                } else {
                    blockers.push(blocker(
                        CheckId::TailscaleDispatch,
                        "insufficient_reachable_tailscale_peers",
                        BlockerKind::FailedCheck,
                        None,
                        format!(
                            "only {verified_reachable} Tailscale peer(s) verified for dispatch; need at least {}",
                            policy.min_reachable_peers
                        ),
                    ));
                }
            }
            summary_verified_reachable = Some((verified_reachable, unprobed_peers));
        }
    }

    let status = status_from_blockers(&blockers);
    let summary = match status {
        CheckStatus::Pass => match summary_verified_reachable {
            Some((verified, 0)) => {
                format!("Tailscale up and {verified} peer(s) verified dispatch-reachable")
            }
            Some((verified, unprobed)) => format!(
                "Tailscale up and at least {verified} peer(s) verified dispatch-reachable ({unprobed} optional peer probe(s) unknown)"
            ),
            None => "Tailscale up and peer dispatch verified".to_string(),
        },
        CheckStatus::Fail => format!(
            "Tailscale peer dispatch blocked ({} blocker(s))",
            blockers.len()
        ),
        CheckStatus::Unknown => format!(
            "Tailscale peer dispatch status unknown ({} unread probe(s))",
            blockers.len()
        ),
    };

    CheckReport {
        id: CheckId::TailscaleDispatch,
        status,
        summary,
        metrics,
        blockers,
    }
}

fn evaluate_ui_connectivity(probe: &UiConnectivityProbe, policy: &CutoverPolicy) -> CheckReport {
    let mut blockers = Vec::new();
    let mut metrics = BTreeMap::new();

    if !policy.require_desktop_ui && !policy.require_phone_ui {
        blockers.push(blocker(
            CheckId::UiConnectivity,
            "no_required_ui_surface",
            BlockerKind::InvalidInput,
            None,
            "cutover policy must require at least one UI surface (desktop or phone)".to_string(),
        ));
    }

    evaluate_ui_surface(
        "desktop",
        policy.require_desktop_ui,
        probe.desktop.as_ref(),
        policy.max_ui_heartbeat_age_secs,
        &mut metrics,
        &mut blockers,
    );
    evaluate_ui_surface(
        "phone",
        policy.require_phone_ui,
        probe.phone.as_ref(),
        policy.max_ui_heartbeat_age_secs,
        &mut metrics,
        &mut blockers,
    );

    let status = status_from_blockers(&blockers);
    let summary = match status {
        CheckStatus::Pass => {
            "required desktop/phone UI surfaces connected to fw-daemon and detached from T3 Code"
                .to_string()
        }
        CheckStatus::Fail => format!(
            "desktop/phone UI connectivity blocked ({} blocker(s))",
            blockers.len()
        ),
        CheckStatus::Unknown => format!(
            "desktop/phone UI connectivity status unknown ({} unread probe(s))",
            blockers.len()
        ),
    };

    CheckReport {
        id: CheckId::UiConnectivity,
        status,
        summary,
        metrics,
        blockers,
    }
}

fn evaluate_ui_surface(
    surface: &'static str,
    required: bool,
    probe: Option<&UiClientProbe>,
    max_heartbeat_age_secs: Option<u64>,
    metrics: &mut BTreeMap<String, String>,
    blockers: &mut Vec<CutoverBlocker>,
) {
    let Some(client) = probe else {
        metrics.insert(
            format!("{surface}.connected_to_daemon"),
            UNKNOWN_VALUE.to_string(),
        );
        metrics.insert(
            format!("{surface}.still_bound_to_t3"),
            UNKNOWN_VALUE.to_string(),
        );
        metrics.insert(
            format!("{surface}.active_sessions"),
            UNKNOWN_VALUE.to_string(),
        );
        metrics.insert(
            format!("{surface}.last_heartbeat_age_secs"),
            UNKNOWN_VALUE.to_string(),
        );
        if required {
            metrics.insert(
                format!("{surface}.status"),
                CheckStatus::Unknown.as_str().to_string(),
            );
            blockers.push(blocker(
                CheckId::UiConnectivity,
                "ui_probe_unknown",
                BlockerKind::UnknownProbe,
                Some(surface.to_string()),
                format!("{surface} UI connectivity probe is unknown (not collected)"),
            ));
        } else {
            metrics.insert(format!("{surface}.status"), "not_required".to_string());
        }
        return;
    };

    metrics.insert(
        format!("{surface}.connected_to_daemon"),
        format_optional_bool(client.connected_to_daemon).to_string(),
    );
    metrics.insert(
        format!("{surface}.still_bound_to_t3"),
        format_optional_bool(client.still_bound_to_t3).to_string(),
    );
    metrics.insert(
        format!("{surface}.active_sessions"),
        format_optional_usize(client.active_sessions),
    );
    metrics.insert(
        format!("{surface}.last_heartbeat_age_secs"),
        format_optional_u64(client.last_heartbeat_age_secs),
    );

    let mut surface_blockers = Vec::new();

    if client.still_bound_to_t3 == Some(true) {
        surface_blockers.push(blocker(
            CheckId::UiConnectivity,
            "ui_still_bound_to_t3",
            BlockerKind::FailedCheck,
            Some(surface.to_string()),
            format!("{surface} UI is still bound to T3 Code instead of standalone fw-daemon"),
        ));
    }

    if !required {
        let surface_status = if surface_blockers.is_empty() {
            "not_required"
        } else {
            CheckStatus::Fail.as_str()
        };
        metrics.insert(format!("{surface}.status"), surface_status.to_string());
        blockers.extend(surface_blockers);
        return;
    }

    match client.connected_to_daemon {
        Some(true) => {}
        Some(false) => surface_blockers.push(blocker(
            CheckId::UiConnectivity,
            "ui_not_connected_to_daemon",
            BlockerKind::FailedCheck,
            Some(surface.to_string()),
            format!("{surface} UI is not connected to fw-daemon"),
        )),
        None => surface_blockers.push(blocker(
            CheckId::UiConnectivity,
            "ui_connection_unknown",
            BlockerKind::UnknownProbe,
            Some(surface.to_string()),
            format!("{surface} UI connection to fw-daemon is unknown"),
        )),
    }

    if client.still_bound_to_t3.is_none() {
        surface_blockers.push(blocker(
            CheckId::UiConnectivity,
            "ui_t3_detachment_unknown",
            BlockerKind::UnknownProbe,
            Some(surface.to_string()),
            format!("{surface} UI T3 detachment status is unknown"),
        ));
    }

    match client.active_sessions {
        Some(n) if n > 0 => {}
        Some(0) => surface_blockers.push(blocker(
            CheckId::UiConnectivity,
            "ui_zero_active_sessions",
            BlockerKind::FailedCheck,
            Some(surface.to_string()),
            format!("{surface} UI reports 0 active fw-daemon sessions"),
        )),
        None => surface_blockers.push(blocker(
            CheckId::UiConnectivity,
            "ui_active_sessions_unknown",
            BlockerKind::UnknownProbe,
            Some(surface.to_string()),
            format!("{surface} UI active session count is unknown"),
        )),
        Some(_) => {}
    }

    if let Some(max_age) = max_heartbeat_age_secs {
        match client.last_heartbeat_age_secs {
            Some(age) if age <= max_age => {}
            Some(age) => surface_blockers.push(blocker(
                CheckId::UiConnectivity,
                "ui_heartbeat_stale",
                BlockerKind::FailedCheck,
                Some(surface.to_string()),
                format!("{surface} UI fw-daemon heartbeat is stale ({age}s > {max_age}s limit)"),
            )),
            None => surface_blockers.push(blocker(
                CheckId::UiConnectivity,
                "ui_heartbeat_age_unknown",
                BlockerKind::UnknownProbe,
                Some(surface.to_string()),
                format!("{surface} UI fw-daemon heartbeat age is unknown"),
            )),
        }
    }

    let surface_status = status_from_blockers(&surface_blockers);
    metrics.insert(
        format!("{surface}.status"),
        surface_status.as_str().to_string(),
    );
    blockers.extend(surface_blockers);
}

fn blocker(
    check: CheckId,
    code: &'static str,
    kind: BlockerKind,
    subject: Option<String>,
    message: String,
) -> CutoverBlocker {
    CutoverBlocker {
        check,
        code,
        kind,
        subject,
        message,
    }
}

fn status_from_blockers(blockers: &[CutoverBlocker]) -> CheckStatus {
    if blockers
        .iter()
        .any(|b| matches!(b.kind, BlockerKind::FailedCheck | BlockerKind::InvalidInput))
    {
        CheckStatus::Fail
    } else if blockers.iter().any(|b| b.kind == BlockerKind::UnknownProbe) {
        CheckStatus::Unknown
    } else {
        CheckStatus::Pass
    }
}

fn is_valid_identifier(raw: &str) -> bool {
    !raw.is_empty() && !raw.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn normalize_identifier(raw: &str) -> Option<String> {
    is_valid_identifier(raw).then(|| raw.to_ascii_lowercase())
}

fn is_valid_path_text(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty() && !raw.chars().any(char::is_control)
}

fn partition_schedule_ids(ids: &[String]) -> (BTreeSet<String>, usize) {
    let mut valid = BTreeSet::new();
    let mut invalid = 0usize;
    for id in ids {
        if is_valid_identifier(id) {
            valid.insert(id.clone());
        } else {
            invalid += 1;
        }
    }
    (valid, invalid)
}

fn join_btree_set(set: &BTreeSet<String>) -> String {
    let mut out = String::new();
    for (idx, item) in set.iter().enumerate() {
        if idx > 0 {
            out.push_str(", ");
        }
        out.push_str(item);
    }
    out
}

fn has_t3_userdata_pair(segments: &[String]) -> bool {
    segments
        .windows(2)
        .any(|pair| pair[0] == ".t3" && pair[1] == "userdata")
}

fn is_windows_drive_segment(seg: &str) -> bool {
    let bytes = seg.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn push_blockers_json(out: &mut String, blockers: &[CutoverBlocker]) {
    for (idx, b) in blockers.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push('{');
        out.push_str("\"check\":");
        push_json_str(out, b.check.as_str());
        out.push_str(",\"code\":");
        push_json_str(out, b.code);
        out.push_str(",\"kind\":");
        push_json_str(out, b.kind.as_str());
        out.push_str(",\"subject\":");
        match &b.subject {
            Some(subject) => push_json_str(out, subject),
            None => out.push_str("null"),
        }
        out.push_str(",\"message\":");
        push_json_str(out, &b.message);
        out.push('}');
    }
}

fn push_json_str(out: &mut String, text: &str) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready_snapshot() -> StandaloneCutoverSnapshot {
        StandaloneCutoverSnapshot {
            schedules: DaemonSchedulesProbe {
                daemon_reachable: Some(true),
                native_scheduler_enabled: Some(true),
                legacy_t3_schedule_count: Some(5),
                native_migrated_count: Some(5),
                verified_schedule_count: Some(5),
                unmigrated_schedule_ids: Vec::new(),
                unverified_schedule_ids: Vec::new(),
            },
            providers: vec![
                ProviderAuthProbe {
                    provider_id: "claude".to_string(),
                    native_auth_ok: Some(true),
                    auth_source_path: Some("C:/Users/example-user/.claude/.credentials.json".to_string()),
                    uses_t3_userdata: Some(false),
                    inspected_paths: vec!["C:/Users/example-user/.claude/settings.json".to_string()],
                },
                ProviderAuthProbe {
                    provider_id: "codex".to_string(),
                    native_auth_ok: Some(true),
                    auth_source_path: Some("C:/Users/example-user/.codex/auth.json".to_string()),
                    uses_t3_userdata: Some(false),
                    inspected_paths: Vec::new(),
                },
                ProviderAuthProbe {
                    provider_id: "agy".to_string(),
                    native_auth_ok: Some(true),
                    auth_source_path: Some("C:/Users/example-user/.fleet-watch/auth/agy.json".to_string()),
                    uses_t3_userdata: Some(false),
                    inspected_paths: Vec::new(),
                },
                ProviderAuthProbe {
                    provider_id: "bonsai".to_string(),
                    native_auth_ok: Some(true),
                    auth_source_path: Some(
                        "C:/Users/example-user/.fleet-watch/providers/bonsai.json".to_string(),
                    ),
                    uses_t3_userdata: Some(false),
                    inspected_paths: Vec::new(),
                },
            ],
            tailscale: TailscaleDispatchProbe {
                tailscale_up: Some(true),
                local_tailnet_ip: Some("100.64.0.10".to_string()),
                peers: Some(vec![TailscalePeerProbe {
                    peer_id: "worker-linux".to_string(),
                    required: true,
                    tailscale_reachable: Some(true),
                    dispatch_reachable: Some(true),
                    latency_ms: Some(14),
                }]),
            },
            ui: UiConnectivityProbe {
                desktop: Some(UiClientProbe {
                    connected_to_daemon: Some(true),
                    still_bound_to_t3: Some(false),
                    active_sessions: Some(1),
                    last_heartbeat_age_secs: Some(7),
                }),
                phone: Some(UiClientProbe {
                    connected_to_daemon: Some(true),
                    still_bound_to_t3: Some(false),
                    active_sessions: Some(1),
                    last_heartbeat_age_secs: Some(19),
                }),
            },
        }
    }

    #[test]
    fn ready_snapshot_passes_all_four_prerequisites() {
        let report = evaluate_standalone_cutover_default(&ready_snapshot());

        assert_eq!(report.schema_version, CUTOVER_SCHEMA_VERSION);
        assert_eq!(report.verdict, CutoverVerdict::Ready);
        assert!(report.can_disable_t3);
        assert!(report.is_ready());
        assert!(report.blockers.is_empty());
        assert_eq!(report.passed_check_count, 4);
        assert_eq!(report.failed_check_count, 0);
        assert_eq!(report.unknown_probe_count, 0);

        for id in [
            CheckId::DaemonSchedules,
            CheckId::ProviderAuth,
            CheckId::TailscaleDispatch,
            CheckId::UiConnectivity,
        ] {
            let check = report.check(id).expect("check present");
            assert_eq!(check.status, CheckStatus::Pass);
            assert!(check.blockers.is_empty());
        }
    }

    #[test]
    fn completely_unread_snapshot_fails_closed_with_unknown_never_zero() {
        let report = evaluate_standalone_cutover_default(&StandaloneCutoverSnapshot::default());

        assert_eq!(report.verdict, CutoverVerdict::Unknown);
        assert!(!report.can_disable_t3);
        assert!(!report.is_ready());
        assert_eq!(report.passed_check_count, 0);
        assert_eq!(report.failed_check_count, 0);
        assert!(report.unknown_probe_count >= 12);

        let sched = report.check(CheckId::DaemonSchedules).unwrap();
        assert_eq!(sched.status, CheckStatus::Unknown);
        assert_eq!(sched.metrics["daemon_reachable"], UNKNOWN_VALUE);
        assert_eq!(sched.metrics["native_scheduler_enabled"], UNKNOWN_VALUE);
        assert_eq!(sched.metrics["legacy_t3_schedules"], UNKNOWN_VALUE);
        assert_eq!(sched.metrics["native_migrated_schedules"], UNKNOWN_VALUE);
        assert_eq!(sched.metrics["verified_schedules"], UNKNOWN_VALUE);
        assert_eq!(sched.metrics["unmigrated_schedule_ids"], UNKNOWN_VALUE);
        assert_eq!(sched.metrics["unverified_schedule_ids"], UNKNOWN_VALUE);

        let auth = report.check(CheckId::ProviderAuth).unwrap();
        assert_eq!(auth.status, CheckStatus::Unknown);
        assert_eq!(auth.metrics["verified_providers"], UNKNOWN_VALUE);
        for provider in REQUIRED_PROVIDERS {
            assert_eq!(
                auth.metrics[&format!("provider.{provider}.status")],
                UNKNOWN_VALUE
            );
            assert_eq!(
                auth.metrics[&format!("provider.{provider}.native_auth_ok")],
                UNKNOWN_VALUE
            );
            assert_eq!(
                auth.metrics[&format!("provider.{provider}.t3_independent")],
                UNKNOWN_VALUE
            );
        }

        let ts = report.check(CheckId::TailscaleDispatch).unwrap();
        assert_eq!(ts.status, CheckStatus::Unknown);
        assert_eq!(ts.metrics["tailscale_up"], UNKNOWN_VALUE);
        assert_eq!(ts.metrics["total_peers"], UNKNOWN_VALUE);
        assert_eq!(ts.metrics["reachable_peers"], UNKNOWN_VALUE);

        let ui = report.check(CheckId::UiConnectivity).unwrap();
        assert_eq!(ui.status, CheckStatus::Unknown);
        assert_eq!(ui.metrics["desktop.active_sessions"], UNKNOWN_VALUE);
        assert_eq!(ui.metrics["phone.active_sessions"], UNKNOWN_VALUE);
        assert_eq!(ui.metrics["desktop.last_heartbeat_age_secs"], UNKNOWN_VALUE);
        assert_eq!(ui.metrics["phone.last_heartbeat_age_secs"], UNKNOWN_VALUE);
    }

    #[test]
    fn explicit_zero_schedules_passes_when_genuinely_probed() {
        let mut snap = ready_snapshot();
        snap.schedules.legacy_t3_schedule_count = Some(0);
        snap.schedules.native_migrated_count = Some(0);
        snap.schedules.verified_schedule_count = Some(0);

        let report = evaluate_standalone_cutover_default(&snap);
        assert!(report.is_ready());
        let sched = report.check(CheckId::DaemonSchedules).unwrap();
        assert_eq!(sched.metrics["legacy_t3_schedules"], "0");
        assert_eq!(sched.metrics["native_migrated_schedules"], "0");
        assert_eq!(sched.metrics["verified_schedules"], "0");
        assert_eq!(sched.metrics["unmigrated_schedule_ids"], "0");
        assert_eq!(sched.metrics["unverified_schedule_ids"], "0");
    }

    #[test]
    fn schedule_migration_gaps_and_inconsistent_counts_block_cutover() {
        let mut snap = ready_snapshot();
        snap.schedules.legacy_t3_schedule_count = Some(5);
        snap.schedules.native_migrated_count = Some(3);
        snap.schedules.verified_schedule_count = Some(4);
        snap.schedules.unmigrated_schedule_ids = vec!["hourly-pulse".to_string()];
        snap.schedules.unverified_schedule_ids = vec!["nightly-digest".to_string()];

        let report = evaluate_standalone_cutover_default(&snap);
        assert_eq!(report.verdict, CutoverVerdict::Blocked);
        assert!(!report.can_disable_t3);

        let codes: BTreeSet<&str> = report
            .blockers_for(CheckId::DaemonSchedules)
            .into_iter()
            .map(|b| b.code)
            .collect();
        assert!(codes.contains("schedules_not_fully_migrated"));
        assert!(codes.contains("verified_exceeds_migrated"));
        assert!(codes.contains("schedules_not_fully_verified"));
        assert!(codes.contains("unmigrated_schedules_remaining"));
        assert!(codes.contains("unverified_schedules_remaining"));
    }

    #[test]
    fn detects_t3_userdata_across_windows_posix_case_and_traversal_paths() {
        assert!(references_t3_userdata(
            r"C:\Users\example-user\.t3\userdata\providers\antigravity\auth.json"
        ));
        assert!(references_t3_userdata(
            "~/.t3/userdata/providers/claude/token.json"
        ));
        assert!(references_t3_userdata("/home/example-user/.T3/UserData/codex"));
        assert!(references_t3_userdata(
            r"C:/Users/example-user/.t3/tmp/../userdata/agy.json"
        ));
        assert!(references_t3_userdata(
            r"C:/Users/example-user/.t3/userdata/../escape.json"
        ));
        assert!(references_t3_userdata(r"\\?\C:\Users\example-user\.t3\userdata"));
        assert!(references_t3_userdata(r"C:.t3\userdata\auth.json"));
        assert!(references_t3_userdata(".t3/userdata"));

        assert!(!references_t3_userdata(
            r"C:\Users\example-user\.claude\.credentials.json"
        ));
        assert!(!references_t3_userdata("C:/Users/example-user/.codex/auth.json"));
        assert!(!references_t3_userdata(
            "C:/Users/example-user/.fleet-watch/providers/bonsai.json"
        ));
        assert!(!references_t3_userdata("C:/Users/example-user/my.t3/userdata/a"));
        assert!(!references_t3_userdata(
            "C:/Users/example-user/.t3/userdata-backup/a"
        ));
        assert!(!references_t3_userdata("C:/Users/example-user/.t3/bin/cli"));
    }

    #[test]
    fn provider_auth_rejects_t3_userdata_even_if_flag_says_false() {
        let mut snap = ready_snapshot();
        snap.providers[2].auth_source_path =
            Some(r"C:\Users\example-user\.t3\userdata\providers\antigravity\auth.json".to_string());
        snap.providers[2].uses_t3_userdata = Some(false);

        let report = evaluate_standalone_cutover_default(&snap);
        assert_eq!(report.verdict, CutoverVerdict::Blocked);
        assert!(!report.can_disable_t3);

        let auth = report.check(CheckId::ProviderAuth).unwrap();
        assert_eq!(auth.status, CheckStatus::Fail);
        assert_eq!(auth.metrics["provider.agy.t3_independent"], "false");
        assert_eq!(auth.metrics["provider.agy.status"], "fail");
        assert!(auth.blockers.iter().any(|b| {
            b.code == "provider_auth_depends_on_t3_userdata" && b.subject.as_deref() == Some("agy")
        }));
    }

    #[test]
    fn provider_auth_rejects_t3_userdata_in_inspected_paths_and_missing_required() {
        let mut snap = ready_snapshot();
        snap.providers[0]
            .inspected_paths
            .push("C:/Users/example-user/.t3/userdata/providers/claude/cache.db".to_string());
        snap.providers.retain(|p| p.provider_id != "bonsai");

        let report = evaluate_standalone_cutover_default(&snap);
        assert_eq!(report.verdict, CutoverVerdict::Blocked);
        assert!(!report.can_disable_t3);

        let auth = report.check(CheckId::ProviderAuth).unwrap();
        assert_eq!(auth.metrics["verified_providers"], UNKNOWN_VALUE);
        assert_eq!(auth.metrics["unknown_providers"], "1");
        assert_eq!(auth.metrics["provider.bonsai.status"], UNKNOWN_VALUE);
        assert!(auth.blockers.iter().any(|b| {
            b.code == "provider_inspected_path_depends_on_t3_userdata"
                && b.subject.as_deref() == Some("claude")
        }));
        assert!(auth.blockers.iter().any(|b| {
            b.code == "provider_probe_missing"
                && b.kind == BlockerKind::UnknownProbe
                && b.subject.as_deref() == Some("bonsai")
        }));
    }

    #[test]
    fn provider_auth_rejects_duplicate_case_insensitive_probes() {
        let mut snap = ready_snapshot();
        snap.providers.push(ProviderAuthProbe {
            provider_id: "CLAUDE".to_string(),
            native_auth_ok: Some(true),
            auth_source_path: Some("C:/Users/example-user/.claude/alt.json".to_string()),
            uses_t3_userdata: Some(false),
            inspected_paths: Vec::new(),
        });

        let report = evaluate_standalone_cutover_default(&snap);
        assert_eq!(report.verdict, CutoverVerdict::Blocked);
        assert!(
            report
                .blockers_for(CheckId::ProviderAuth)
                .iter()
                .any(|b| b.code == "duplicate_provider_probe"
                    && b.subject.as_deref() == Some("claude"))
        );
    }

    #[test]
    fn tailscale_distinguishes_unread_peer_probe_from_zero_observed_peers() {
        let mut unread = ready_snapshot();
        unread.tailscale.peers = None;
        let unread_report = evaluate_standalone_cutover_default(&unread);
        assert_eq!(unread_report.verdict, CutoverVerdict::Unknown);
        assert!(!unread_report.can_disable_t3);
        let ts_unread = unread_report.check(CheckId::TailscaleDispatch).unwrap();
        assert_eq!(ts_unread.metrics["total_peers"], UNKNOWN_VALUE);
        assert_eq!(ts_unread.metrics["reachable_peers"], UNKNOWN_VALUE);

        let mut empty = ready_snapshot();
        empty.tailscale.peers = Some(Vec::new());
        let empty_report = evaluate_standalone_cutover_default(&empty);
        assert_eq!(empty_report.verdict, CutoverVerdict::Blocked);
        assert!(!empty_report.can_disable_t3);
        let ts_empty = empty_report.check(CheckId::TailscaleDispatch).unwrap();
        assert_eq!(ts_empty.metrics["total_peers"], "0");
        assert_eq!(ts_empty.metrics["reachable_peers"], "0");
        assert!(
            ts_empty
                .blockers
                .iter()
                .any(|b| b.code == "insufficient_reachable_tailscale_peers")
        );
    }

    #[test]
    fn tailscale_unprobed_peer_reports_unknown_reachable_count_never_zero() {
        let mut snap = ready_snapshot();
        snap.tailscale.peers = Some(vec![TailscalePeerProbe {
            peer_id: "mac-mini".to_string(),
            required: false,
            tailscale_reachable: None,
            dispatch_reachable: None,
            latency_ms: None,
        }]);

        let report = evaluate_standalone_cutover_default(&snap);
        assert_eq!(report.verdict, CutoverVerdict::Unknown);
        assert!(!report.can_disable_t3);
        let ts = report.check(CheckId::TailscaleDispatch).unwrap();
        assert_eq!(ts.metrics["total_peers"], "1");
        assert_eq!(ts.metrics["reachable_peers"], UNKNOWN_VALUE);
        assert_eq!(ts.metrics["peer.mac-mini.latency_ms"], UNKNOWN_VALUE);
        assert!(
            ts.blockers
                .iter()
                .any(|b| b.code == "tailscale_reachable_peers_unknown")
        );
    }

    #[test]
    fn ui_connectivity_blocks_t3_binding_stale_heartbeat_and_zero_sessions() {
        let mut snap = ready_snapshot();
        snap.ui.desktop = Some(UiClientProbe {
            connected_to_daemon: Some(true),
            still_bound_to_t3: Some(true),
            active_sessions: Some(0),
            last_heartbeat_age_secs: Some(121),
        });
        snap.ui.phone = None;

        let report = evaluate_standalone_cutover_default(&snap);
        assert_eq!(report.verdict, CutoverVerdict::Blocked);
        assert!(!report.can_disable_t3);

        let ui = report.check(CheckId::UiConnectivity).unwrap();
        assert_eq!(ui.status, CheckStatus::Fail);
        assert_eq!(ui.metrics["desktop.status"], "fail");
        assert_eq!(ui.metrics["phone.status"], UNKNOWN_VALUE);
        assert_eq!(ui.metrics["phone.active_sessions"], UNKNOWN_VALUE);

        let codes: BTreeSet<&str> = ui.blockers.iter().map(|b| b.code).collect();
        assert!(codes.contains("ui_still_bound_to_t3"));
        assert!(codes.contains("ui_zero_active_sessions"));
        assert!(codes.contains("ui_heartbeat_stale"));
        assert!(codes.contains("ui_probe_unknown"));
    }

    #[test]
    fn invalid_policy_fails_closed() {
        let policy = CutoverPolicy {
            required_providers: Vec::new(),
            min_reachable_peers: 0,
            require_desktop_ui: false,
            require_phone_ui: false,
            max_ui_heartbeat_age_secs: Some(60),
        };

        let report = evaluate_standalone_cutover(&ready_snapshot(), &policy);
        assert_eq!(report.verdict, CutoverVerdict::Blocked);
        assert!(!report.can_disable_t3);
        let codes: BTreeSet<&str> = report.blockers.iter().map(|b| b.code).collect();
        assert!(codes.contains("empty_required_providers"));
        assert!(codes.contains("invalid_min_reachable_peers"));
        assert!(codes.contains("no_required_ui_surface"));
    }

    #[test]
    fn checklist_and_json_render_deterministically_with_escaped_strings() {
        let mut snap = ready_snapshot();
        snap.providers[0].auth_source_path =
            Some(r#"C:\Users\example-user\.t3\userdata\"quoted"\claude.json"#.to_string());

        let report = evaluate_standalone_cutover_default(&snap);
        let checklist = report.render_checklist();
        assert!(checklist.contains("verdict=blocked"));
        assert!(checklist.contains("can_disable_t3=false"));
        assert!(checklist.contains("provider_auth_depends_on_t3_userdata"));

        let json = report.to_json();
        assert!(json.starts_with("{\"schema_version\":1,\"verdict\":\"blocked\""));
        assert!(json.contains("\"can_disable_t3\":false"));
        assert!(json.contains(r#"\\\"quoted\"\\claude.json"#));
        assert!(json.ends_with("]}"));
    }

    #[test]
    fn provider_t3_independence_handles_clean_path_flag_and_unknown_cases() {
        let mut snap = ready_snapshot();
        // Clean path alone proves independence when uses_t3_userdata is None.
        snap.providers[0].uses_t3_userdata = None;
        // Explicit false flag alone proves independence when auth_source_path is None (e.g., env/keychain).
        snap.providers[1].auth_source_path = None;
        snap.providers[1].uses_t3_userdata = Some(false);
        assert!(evaluate_standalone_cutover_default(&snap).is_ready());

        // Neither path nor flag provided -> fail closed as Unknown.
        snap.providers[3].auth_source_path = None;
        snap.providers[3].uses_t3_userdata = None;
        let report = evaluate_standalone_cutover_default(&snap);
        assert_eq!(report.verdict, CutoverVerdict::Unknown);
        assert!(!report.can_disable_t3);
        let auth = report.check(CheckId::ProviderAuth).unwrap();
        assert_eq!(
            auth.metrics["provider.bonsai.t3_independent"],
            UNKNOWN_VALUE
        );
        assert!(auth.blockers.iter().any(|b| {
            b.code == "provider_t3_independence_unknown" && b.subject.as_deref() == Some("bonsai")
        }));
    }

    #[test]
    fn optional_ui_surface_allows_missing_probe_but_still_blocks_t3_binding() {
        let policy = CutoverPolicy {
            require_phone_ui: false,
            ..CutoverPolicy::default()
        };

        let mut snap = ready_snapshot();
        snap.ui.phone = None;
        let ready = evaluate_standalone_cutover(&snap, &policy);
        assert!(ready.is_ready());
        let ui = ready.check(CheckId::UiConnectivity).unwrap();
        assert_eq!(ui.metrics["phone.status"], "not_required");
        assert_eq!(ui.metrics["phone.active_sessions"], UNKNOWN_VALUE);

        snap.ui.phone = Some(UiClientProbe {
            connected_to_daemon: Some(false),
            still_bound_to_t3: Some(true),
            active_sessions: Some(1),
            last_heartbeat_age_secs: Some(5),
        });
        let blocked = evaluate_standalone_cutover(&snap, &policy);
        assert_eq!(blocked.verdict, CutoverVerdict::Blocked);
        assert!(!blocked.can_disable_t3);
        assert!(
            blocked
                .blockers_for(CheckId::UiConnectivity)
                .iter()
                .any(|b| b.code == "ui_still_bound_to_t3" && b.subject.as_deref() == Some("phone"))
        );
    }

    #[test]
    fn optional_unprobed_tailscale_peer_passes_when_required_peer_satisfies_threshold() {
        let mut snap = ready_snapshot();
        snap.tailscale
            .peers
            .as_mut()
            .unwrap()
            .push(TailscalePeerProbe {
                peer_id: "optional-mac".to_string(),
                required: false,
                tailscale_reachable: None,
                dispatch_reachable: None,
                latency_ms: None,
            });

        let report = evaluate_standalone_cutover_default(&snap);
        assert!(report.is_ready());
        let ts = report.check(CheckId::TailscaleDispatch).unwrap();
        assert_eq!(ts.metrics["total_peers"], "2");
        assert_eq!(ts.metrics["reachable_peers"], UNKNOWN_VALUE);
        assert!(ts.summary.contains("at least 1 peer(s)"));
    }
}
