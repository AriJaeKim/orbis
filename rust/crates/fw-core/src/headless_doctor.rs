//! Standalone headless `fw-daemon --doctor` diagnostics model.
//!
//! Pure `std` Rust health-evaluation and rendering contract for standalone
//! headless Fleet Watch installs. Evaluates six core probes against explicit
//! targets:
//!
//! 1. `fw-daemon` RSS against the 15 MB smart-glasses memory target.
//! 2. Idle CPU utilization against the 1% target.
//! 3. Tailscale Serve availability and endpoint status.
//! 4. Connected provider inventory.
//! 5. Schedule store integrity (and optional job count).
//! 6. Local RAG index size (and optional file/chunk counts).
//!
//! Fail-closed reporting invariant: every unread or invalid probe is explicitly
//! reported as `"unknown"` in both human table and JSON outputs and is **never**
//! coerced to `0` or `0.0`. Observed zero values (such as `0.0%` idle CPU, `0`
//! connected providers, or a `0 B` empty RAG index) remain distinct from unread
//! probes.

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fmt::{self, Write as _};

/// Versioned schema identifier emitted in JSON and table headers.
pub const SCHEMA_VERSION: &str = "fleet-watch.headless-doctor/1";

/// Canonical label emitted for any unread or invalid probe reading.
pub const UNKNOWN_LABEL: &str = "unknown";

/// Bytes per megabyte (MiB) used for RSS memory targets and display.
pub const BYTES_PER_MB: u64 = 1024 * 1024;

/// Smart-glasses RSS target in megabytes (15 MB).
pub const SMART_GLASSES_RSS_TARGET_MB: f64 = 15.0;

/// Smart-glasses RSS target in bytes (`15 * 1024 * 1024`).
pub const SMART_GLASSES_RSS_TARGET_BYTES: u64 = 15 * BYTES_PER_MB;

/// Default idle CPU target percentage (1.0%).
pub const IDLE_CPU_TARGET_PCT: f64 = 1.0;

/// Maximum provider names listed inline in the human table's observed column.
const MAX_INLINE_PROVIDERS: usize = 4;

/// Stable identifier for each headless doctor diagnostic check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CheckId {
    DaemonRss,
    IdleCpu,
    TailscaleServe,
    ConnectedProviders,
    ScheduleStore,
    RagIndex,
}

impl CheckId {
    /// Machine-readable snake_case identifier.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DaemonRss => "daemon_rss",
            Self::IdleCpu => "idle_cpu",
            Self::TailscaleServe => "tailscale_serve",
            Self::ConnectedProviders => "connected_providers",
            Self::ScheduleStore => "schedule_store",
            Self::RagIndex => "rag_index",
        }
    }

    /// Human-readable label shown in the table renderer.
    pub const fn label(self) -> &'static str {
        match self {
            Self::DaemonRss => "fw-daemon RSS",
            Self::IdleCpu => "Idle CPU",
            Self::TailscaleServe => "Tailscale Serve",
            Self::ConnectedProviders => "Connected Providers",
            Self::ScheduleStore => "Schedule Store",
            Self::RagIndex => "RAG Index",
        }
    }
}

/// Evaluation status for an individual diagnostic check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CheckStatus {
    Pass,
    Warn,
    Fail,
    Unknown,
}

impl CheckStatus {
    /// Lowercase machine-readable status name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Warn => "warn",
            Self::Fail => "fail",
            Self::Unknown => UNKNOWN_LABEL,
        }
    }

    /// Uppercase badge shown in the human table renderer.
    pub const fn as_upper(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Warn => "WARN",
            Self::Fail => "FAIL",
            Self::Unknown => "UNKNOWN",
        }
    }
}

/// Aggregate health verdict across all checks in a report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OverallHealth {
    /// Every check passed with zero warnings, failures, or unread probes.
    Healthy,
    /// No check failed, but at least one check warned or was unread (`unknown`).
    Degraded,
    /// At least one check failed its target or integrity invariant.
    Unhealthy,
    /// Every probe was unread (`unknown`); no health signal was observed.
    Unknown,
}

impl OverallHealth {
    /// Lowercase machine-readable overall verdict.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::Degraded => "degraded",
            Self::Unhealthy => "unhealthy",
            Self::Unknown => UNKNOWN_LABEL,
        }
    }

    /// Uppercase badge shown in the human table header.
    pub const fn as_upper(self) -> &'static str {
        match self {
            Self::Healthy => "HEALTHY",
            Self::Degraded => "DEGRADED",
            Self::Unhealthy => "UNHEALTHY",
            Self::Unknown => "UNKNOWN",
        }
    }
}

/// Observed state of Tailscale Serve on the headless host.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum TailscaleServeProbe {
    /// Probe was not run or failed to read status.
    #[default]
    Unknown,
    /// Tailscale Serve is active over the tailnet.
    Active {
        /// Optional HTTPS tailnet endpoint if observed.
        endpoint: Option<String>,
    },
    /// Tailscale Serve is explicitly disabled (loopback-only operation).
    Disabled,
    /// Tailscale Serve is configured or expected but unreachable/errored.
    Unreachable {
        /// Optional diagnostic reason if observed.
        reason: Option<String>,
    },
}

impl TailscaleServeProbe {
    /// Lowercase state tag.
    pub const fn state_str(&self) -> &'static str {
        match self {
            Self::Unknown => UNKNOWN_LABEL,
            Self::Active { .. } => "active",
            Self::Disabled => "disabled",
            Self::Unreachable { .. } => "unreachable",
        }
    }

    fn normalized(&self) -> Self {
        match self {
            Self::Unknown => Self::Unknown,
            Self::Active { endpoint } => Self::Active {
                endpoint: sanitize_optional_text(endpoint.as_deref()),
            },
            Self::Disabled => Self::Disabled,
            Self::Unreachable { reason } => Self::Unreachable {
                reason: sanitize_optional_text(reason.as_deref()),
            },
        }
    }
}

/// Observed integrity state of the local schedule store.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ScheduleStoreProbe {
    /// Probe was not run or store could not be inspected.
    #[default]
    Unknown,
    /// Store parsed and passed integrity checks.
    Intact {
        /// Persisted schedule count if observed; `None` renders as `"unknown"`, never `0`.
        job_count: Option<usize>,
    },
    /// Schedule store file does not yet exist on disk.
    Missing,
    /// Schedule store failed integrity validation.
    Corrupt {
        /// Optional diagnostic reason if observed.
        reason: Option<String>,
    },
}

impl ScheduleStoreProbe {
    /// Lowercase state tag.
    pub const fn state_str(&self) -> &'static str {
        match self {
            Self::Unknown => UNKNOWN_LABEL,
            Self::Intact { .. } => "intact",
            Self::Missing => "missing",
            Self::Corrupt { .. } => "corrupt",
        }
    }

    /// Job count when explicitly observed on an intact store.
    pub const fn job_count(&self) -> Option<usize> {
        match self {
            Self::Intact { job_count } => *job_count,
            Self::Unknown | Self::Missing | Self::Corrupt { .. } => None,
        }
    }

    fn normalized(&self) -> Self {
        match self {
            Self::Unknown => Self::Unknown,
            Self::Intact { job_count } => Self::Intact {
                job_count: *job_count,
            },
            Self::Missing => Self::Missing,
            Self::Corrupt { reason } => Self::Corrupt {
                reason: sanitize_optional_text(reason.as_deref()),
            },
        }
    }
}

/// Observed local RAG index size and inventory counts.
///
/// Every field is `Option<u64>`: `None` means unread (`"unknown"`), never `0`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RagIndexProbe {
    /// Total on-disk index size in bytes (`None` = unknown, never `0`).
    pub size_bytes: Option<u64>,
    /// Number of indexed files (`None` = unknown, never `0`).
    pub file_count: Option<u64>,
    /// Number of indexed chunks (`None` = unknown, never `0`).
    pub chunk_count: Option<u64>,
}

/// Target thresholds used to evaluate standalone headless diagnostics.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HeadlessDoctorTargets {
    /// Maximum acceptable `fw-daemon` RSS in bytes (default: 15 MB smart-glasses target).
    pub rss_target_bytes: u64,
    /// Maximum acceptable idle CPU percentage (default: 1.0%).
    pub idle_cpu_target_pct: f64,
    /// Optional advisory upper bound on local RAG index size in bytes.
    pub rag_index_max_bytes: Option<u64>,
}

impl Default for HeadlessDoctorTargets {
    fn default() -> Self {
        Self {
            rss_target_bytes: SMART_GLASSES_RSS_TARGET_BYTES,
            idle_cpu_target_pct: IDLE_CPU_TARGET_PCT,
            rag_index_max_bytes: None,
        }
    }
}

impl HeadlessDoctorTargets {
    fn sanitized(self) -> Self {
        let rss_target_bytes = if self.rss_target_bytes == 0 {
            SMART_GLASSES_RSS_TARGET_BYTES
        } else {
            self.rss_target_bytes
        };
        let idle_cpu_target_pct = normalize_non_negative_f64(Some(self.idle_cpu_target_pct))
            .unwrap_or(IDLE_CPU_TARGET_PCT);
        let rag_index_max_bytes = self.rag_index_max_bytes.filter(|&bytes| bytes > 0);
        Self {
            rss_target_bytes,
            idle_cpu_target_pct,
            rag_index_max_bytes,
        }
    }

    /// Configured RSS target expressed in megabytes (MiB).
    pub fn rss_target_mb(self) -> f64 {
        bytes_to_mb(self.rss_target_bytes)
    }
}

/// Raw probe readings collected for a standalone headless `fw-daemon --doctor` run.
///
/// [`Default`] represents all probes unread (`None` / `Unknown`), never zeros.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HeadlessDoctorProbe {
    /// Observed `fw-daemon` resident set size in bytes (`None` = unknown).
    pub daemon_rss_bytes: Option<u64>,
    /// Observed idle CPU percentage (`None`, negative, or non-finite = unknown).
    pub idle_cpu_pct: Option<f64>,
    /// Observed Tailscale Serve status.
    pub tailscale_serve: TailscaleServeProbe,
    /// Observed connected provider IDs (`None` = probe unread; `Some(vec![])` = 0 observed).
    pub connected_providers: Option<Vec<String>>,
    /// Observed schedule store integrity.
    pub schedule_store: ScheduleStoreProbe,
    /// Observed local RAG index metrics.
    pub rag_index: RagIndexProbe,
}

/// Normalized probe metrics retained inside [`HeadlessDoctorReport`].
#[derive(Debug, Clone, PartialEq)]
pub struct HeadlessDoctorMetrics {
    pub daemon_rss_bytes: Option<u64>,
    pub daemon_rss_mb: Option<f64>,
    pub idle_cpu_pct: Option<f64>,
    pub tailscale_serve: TailscaleServeProbe,
    pub connected_providers: Option<Vec<String>>,
    pub schedule_store: ScheduleStoreProbe,
    pub rag_index: RagIndexProbe,
}

/// One evaluated diagnostic check row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckResult {
    pub id: CheckId,
    pub status: CheckStatus,
    pub observed: String,
    pub target: String,
    pub detail: String,
}

/// Tallies of check statuses in a report.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReportSummary {
    pub pass: usize,
    pub warn: usize,
    pub fail: usize,
    pub unknown: usize,
}

impl ReportSummary {
    /// Total number of evaluated checks.
    pub const fn total(self) -> usize {
        self.pass + self.warn + self.fail + self.unknown
    }
}

/// Structured health report produced for `fw-daemon --doctor`.
#[derive(Debug, Clone, PartialEq)]
pub struct HeadlessDoctorReport {
    pub schema: &'static str,
    pub overall: OverallHealth,
    pub summary: ReportSummary,
    pub targets: HeadlessDoctorTargets,
    pub metrics: HeadlessDoctorMetrics,
    pub checks: Vec<CheckResult>,
}

impl HeadlessDoctorReport {
    /// Evaluates a probe snapshot against [`HeadlessDoctorTargets::default`].
    pub fn evaluate(probe: &HeadlessDoctorProbe) -> Self {
        Self::evaluate_with_targets(probe, HeadlessDoctorTargets::default())
    }

    /// Evaluates a probe snapshot against explicit target thresholds.
    pub fn evaluate_with_targets(
        probe: &HeadlessDoctorProbe,
        targets: HeadlessDoctorTargets,
    ) -> Self {
        let targets = targets.sanitized();
        let daemon_rss_bytes = probe.daemon_rss_bytes;
        let daemon_rss_mb = daemon_rss_bytes.map(bytes_to_mb);
        let idle_cpu_pct = normalize_non_negative_f64(probe.idle_cpu_pct);
        let tailscale_serve = probe.tailscale_serve.normalized();
        let connected_providers = probe
            .connected_providers
            .as_deref()
            .map(normalize_providers);
        let schedule_store = probe.schedule_store.normalized();
        let rag_index = probe.rag_index;

        let checks = vec![
            eval_daemon_rss(daemon_rss_bytes, targets.rss_target_bytes),
            eval_idle_cpu(idle_cpu_pct, targets.idle_cpu_target_pct),
            eval_tailscale_serve(&tailscale_serve),
            eval_connected_providers(connected_providers.as_deref()),
            eval_schedule_store(&schedule_store),
            eval_rag_index(rag_index, targets.rag_index_max_bytes),
        ];

        let mut summary = ReportSummary::default();
        for check in &checks {
            match check.status {
                CheckStatus::Pass => summary.pass += 1,
                CheckStatus::Warn => summary.warn += 1,
                CheckStatus::Fail => summary.fail += 1,
                CheckStatus::Unknown => summary.unknown += 1,
            }
        }

        let overall = if summary.fail > 0 {
            OverallHealth::Unhealthy
        } else if summary.unknown == summary.total() {
            OverallHealth::Unknown
        } else if summary.warn > 0 || summary.unknown > 0 {
            OverallHealth::Degraded
        } else {
            OverallHealth::Healthy
        };

        Self {
            schema: SCHEMA_VERSION,
            overall,
            summary,
            targets,
            metrics: HeadlessDoctorMetrics {
                daemon_rss_bytes,
                daemon_rss_mb,
                idle_cpu_pct,
                tailscale_serve,
                connected_providers,
                schedule_store,
                rag_index,
            },
            checks,
        }
    }

    /// Looks up a single evaluated check by its [`CheckId`].
    pub fn check(&self, id: CheckId) -> Option<&CheckResult> {
        self.checks.iter().find(|check| check.id == id)
    }

    /// Returns `true` only when every check passed with zero warnings, failures, or unknowns.
    pub const fn is_healthy(&self) -> bool {
        matches!(self.overall, OverallHealth::Healthy)
    }

    /// Returns `true` when at least one check failed.
    pub const fn has_failures(&self) -> bool {
        self.summary.fail > 0
    }

    /// Returns `true` when at least one probe was unread (`unknown`).
    pub const fn has_unknowns(&self) -> bool {
        self.summary.unknown > 0
    }

    /// Renders the health report as a deterministic, aligned plain-text table.
    pub fn render_table(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "Fleet Watch Headless Doctor ({})", self.schema);
        let _ = writeln!(
            out,
            "Overall: {} ({} pass, {} warn, {} fail, {} unknown)",
            self.overall.as_upper(),
            self.summary.pass,
            self.summary.warn,
            self.summary.fail,
            self.summary.unknown,
        );
        out.push('\n');

        let headers = ["CHECK", "STATUS", "OBSERVED", "TARGET", "DETAIL"];
        let rows: Vec<[String; 5]> = self
            .checks
            .iter()
            .map(|check| {
                [
                    check.id.label().to_owned(),
                    check.status.as_upper().to_owned(),
                    sanitize_cell(&check.observed),
                    sanitize_cell(&check.target),
                    sanitize_cell(&check.detail),
                ]
            })
            .collect();

        let mut widths = [
            headers[0].chars().count(),
            headers[1].chars().count(),
            headers[2].chars().count(),
            headers[3].chars().count(),
        ];
        for row in &rows {
            for (idx, width) in widths.iter_mut().enumerate() {
                *width = (*width).max(row[idx].chars().count());
            }
        }

        let detail_width = rows
            .iter()
            .map(|row| row[4].chars().count())
            .fold(headers[4].chars().count(), usize::max);

        write_table_row(
            &mut out,
            &[headers[0], headers[1], headers[2], headers[3], headers[4]],
            &widths,
        );
        let sep_0 = "-".repeat(widths[0]);
        let sep_1 = "-".repeat(widths[1]);
        let sep_2 = "-".repeat(widths[2]);
        let sep_3 = "-".repeat(widths[3]);
        let sep_4 = "-".repeat(detail_width);
        write_table_row(&mut out, &[&sep_0, &sep_1, &sep_2, &sep_3, &sep_4], &widths);

        for row in &rows {
            write_table_row(
                &mut out,
                &[&row[0], &row[1], &row[2], &row[3], &row[4]],
                &widths,
            );
        }

        out
    }

    /// Renders the health report as deterministic, pretty-printed RFC 8259 JSON.
    ///
    /// Every unread probe metric is serialized explicitly as `"unknown"` (never `0`).
    pub fn render_json(&self) -> String {
        let mut out = String::new();
        out.push_str("{\n");

        out.push_str("  \"schema\": ");
        push_json_string(&mut out, self.schema);
        out.push_str(",\n");

        out.push_str("  \"overall\": ");
        push_json_string(&mut out, self.overall.as_str());
        out.push_str(",\n");

        out.push_str("  \"summary\": {\n");
        let _ = writeln!(out, "    \"pass\": {},", self.summary.pass);
        let _ = writeln!(out, "    \"warn\": {},", self.summary.warn);
        let _ = writeln!(out, "    \"fail\": {},", self.summary.fail);
        let _ = writeln!(out, "    \"unknown\": {}", self.summary.unknown);
        out.push_str("  },\n");

        out.push_str("  \"targets\": {\n");
        let _ = writeln!(
            out,
            "    \"daemon_rss_bytes\": {},",
            self.targets.rss_target_bytes
        );
        out.push_str("    \"daemon_rss_mb\": ");
        push_json_f64(&mut out, self.targets.rss_target_mb());
        out.push_str(",\n");
        out.push_str("    \"idle_cpu_pct\": ");
        push_json_f64(&mut out, self.targets.idle_cpu_target_pct);
        out.push_str(",\n");
        out.push_str("    \"rag_index_max_bytes\": ");
        match self.targets.rag_index_max_bytes {
            Some(bytes) => {
                let _ = write!(out, "{bytes}");
            }
            None => out.push_str("null"),
        }
        out.push_str("\n  },\n");

        out.push_str("  \"metrics\": {\n");
        out.push_str("    \"daemon_rss_bytes\": ");
        push_json_opt_u64_or_unknown(&mut out, self.metrics.daemon_rss_bytes);
        out.push_str(",\n");

        out.push_str("    \"daemon_rss_mb\": ");
        push_json_opt_f64_or_unknown(&mut out, self.metrics.daemon_rss_mb);
        out.push_str(",\n");

        out.push_str("    \"idle_cpu_pct\": ");
        push_json_opt_f64_or_unknown(&mut out, self.metrics.idle_cpu_pct);
        out.push_str(",\n");

        out.push_str("    \"tailscale_serve\": {\n");
        out.push_str("      \"state\": ");
        push_json_string(&mut out, self.metrics.tailscale_serve.state_str());
        match &self.metrics.tailscale_serve {
            TailscaleServeProbe::Active { endpoint } => {
                out.push_str(",\n      \"endpoint\": ");
                match endpoint {
                    Some(ep) => push_json_string(&mut out, ep),
                    None => push_json_string(&mut out, UNKNOWN_LABEL),
                }
            }
            TailscaleServeProbe::Unreachable { reason: Some(r) } => {
                out.push_str(",\n      \"reason\": ");
                push_json_string(&mut out, r);
            }
            TailscaleServeProbe::Unknown
            | TailscaleServeProbe::Disabled
            | TailscaleServeProbe::Unreachable { reason: None } => {}
        }
        out.push_str("\n    },\n");

        out.push_str("    \"connected_providers\": {\n");
        match &self.metrics.connected_providers {
            Some(providers) => {
                let _ = writeln!(out, "      \"count\": {},", providers.len());
                out.push_str("      \"providers\": [");
                for (idx, provider) in providers.iter().enumerate() {
                    if idx > 0 {
                        out.push_str(", ");
                    }
                    push_json_string(&mut out, provider);
                }
                out.push_str("]\n");
            }
            None => {
                out.push_str("      \"count\": ");
                push_json_string(&mut out, UNKNOWN_LABEL);
                out.push_str(",\n      \"providers\": ");
                push_json_string(&mut out, UNKNOWN_LABEL);
                out.push('\n');
            }
        }
        out.push_str("    },\n");

        out.push_str("    \"schedule_store\": {\n");
        out.push_str("      \"state\": ");
        push_json_string(&mut out, self.metrics.schedule_store.state_str());
        out.push_str(",\n      \"job_count\": ");
        match self.metrics.schedule_store.job_count() {
            Some(count) => {
                let _ = write!(out, "{count}");
            }
            None => push_json_string(&mut out, UNKNOWN_LABEL),
        }
        if let ScheduleStoreProbe::Corrupt { reason: Some(r) } = &self.metrics.schedule_store {
            out.push_str(",\n      \"reason\": ");
            push_json_string(&mut out, r);
        }
        out.push_str("\n    },\n");

        out.push_str("    \"rag_index\": {\n");
        out.push_str("      \"size_bytes\": ");
        push_json_opt_u64_or_unknown(&mut out, self.metrics.rag_index.size_bytes);
        out.push_str(",\n      \"file_count\": ");
        push_json_opt_u64_or_unknown(&mut out, self.metrics.rag_index.file_count);
        out.push_str(",\n      \"chunk_count\": ");
        push_json_opt_u64_or_unknown(&mut out, self.metrics.rag_index.chunk_count);
        out.push_str("\n    }\n");
        out.push_str("  },\n");

        out.push_str("  \"checks\": [\n");
        for (idx, check) in self.checks.iter().enumerate() {
            out.push_str("    {\n");
            out.push_str("      \"id\": ");
            push_json_string(&mut out, check.id.as_str());
            out.push_str(",\n      \"label\": ");
            push_json_string(&mut out, check.id.label());
            out.push_str(",\n      \"status\": ");
            push_json_string(&mut out, check.status.as_str());
            out.push_str(",\n      \"observed\": ");
            push_json_string(&mut out, &check.observed);
            out.push_str(",\n      \"target\": ");
            push_json_string(&mut out, &check.target);
            out.push_str(",\n      \"detail\": ");
            push_json_string(&mut out, &check.detail);
            out.push_str("\n    }");
            if idx + 1 < self.checks.len() {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("  ]\n");
        out.push_str("}\n");
        out
    }
}

impl fmt::Display for HeadlessDoctorReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.render_table())
    }
}

fn eval_daemon_rss(rss_bytes: Option<u64>, target_bytes: u64) -> CheckResult {
    let target_mb = bytes_to_mb(target_bytes);
    let target = format!("<= {target_mb:.2} MB");
    match rss_bytes {
        None => CheckResult {
            id: CheckId::DaemonRss,
            status: CheckStatus::Unknown,
            observed: UNKNOWN_LABEL.to_owned(),
            target,
            detail: "fw-daemon RSS probe unread".to_owned(),
        },
        Some(bytes) => {
            let observed_mb = bytes_to_mb(bytes);
            let observed = format!("{observed_mb:.2} MB");
            if bytes <= target_bytes {
                CheckResult {
                    id: CheckId::DaemonRss,
                    status: CheckStatus::Pass,
                    observed,
                    target,
                    detail: format!("within {target_mb:.2} MB smart-glasses target"),
                }
            } else {
                let over = bytes - target_bytes;
                CheckResult {
                    id: CheckId::DaemonRss,
                    status: CheckStatus::Fail,
                    observed,
                    target,
                    detail: format!(
                        "exceeds {target_mb:.2} MB smart-glasses target by {}",
                        format_size_bytes(over)
                    ),
                }
            }
        }
    }
}

fn eval_idle_cpu(idle_cpu_pct: Option<f64>, target_pct: f64) -> CheckResult {
    let target = format!("<= {target_pct:.2}%");
    match idle_cpu_pct {
        None => CheckResult {
            id: CheckId::IdleCpu,
            status: CheckStatus::Unknown,
            observed: UNKNOWN_LABEL.to_owned(),
            target,
            detail: "idle CPU probe unread".to_owned(),
        },
        Some(pct) => {
            let mut observed = format!("{pct:.2}%");
            if pct > target_pct && observed == format!("{target_pct:.2}%") {
                observed = format!("{pct:.4}%");
            }
            if pct <= target_pct {
                CheckResult {
                    id: CheckId::IdleCpu,
                    status: CheckStatus::Pass,
                    observed,
                    target,
                    detail: format!("within {target_pct:.2}% idle CPU target"),
                }
            } else {
                CheckResult {
                    id: CheckId::IdleCpu,
                    status: CheckStatus::Fail,
                    observed,
                    target,
                    detail: format!("exceeds {target_pct:.2}% idle CPU target"),
                }
            }
        }
    }
}

fn eval_tailscale_serve(probe: &TailscaleServeProbe) -> CheckResult {
    let target = "active".to_owned();
    match probe {
        TailscaleServeProbe::Unknown => CheckResult {
            id: CheckId::TailscaleServe,
            status: CheckStatus::Unknown,
            observed: UNKNOWN_LABEL.to_owned(),
            target,
            detail: "Tailscale Serve probe unread".to_owned(),
        },
        TailscaleServeProbe::Active { endpoint } => CheckResult {
            id: CheckId::TailscaleServe,
            status: CheckStatus::Pass,
            observed: match endpoint {
                Some(ep) => format!("active ({ep})"),
                None => "active".to_owned(),
            },
            target,
            detail: "Tailscale Serve active".to_owned(),
        },
        TailscaleServeProbe::Disabled => CheckResult {
            id: CheckId::TailscaleServe,
            status: CheckStatus::Warn,
            observed: "disabled".to_owned(),
            target,
            detail: "Tailscale Serve disabled (loopback-only)".to_owned(),
        },
        TailscaleServeProbe::Unreachable { reason } => CheckResult {
            id: CheckId::TailscaleServe,
            status: CheckStatus::Fail,
            observed: "unreachable".to_owned(),
            target,
            detail: match reason {
                Some(r) => format!("Tailscale Serve unreachable: {r}"),
                None => "Tailscale Serve unreachable".to_owned(),
            },
        },
    }
}

fn eval_connected_providers(providers: Option<&[String]>) -> CheckResult {
    let target = ">= 1 connected".to_owned();
    match providers {
        None => CheckResult {
            id: CheckId::ConnectedProviders,
            status: CheckStatus::Unknown,
            observed: UNKNOWN_LABEL.to_owned(),
            target,
            detail: "connected providers probe unread".to_owned(),
        },
        Some([]) => CheckResult {
            id: CheckId::ConnectedProviders,
            status: CheckStatus::Warn,
            observed: "0".to_owned(),
            target,
            detail: "no connected providers observed".to_owned(),
        },
        Some(list) => {
            let preview = if list.len() <= MAX_INLINE_PROVIDERS {
                list.join(", ")
            } else {
                let shown = list[..MAX_INLINE_PROVIDERS].join(", ");
                let remaining = list.len() - MAX_INLINE_PROVIDERS;
                format!("{shown}, +{remaining} more")
            };
            let noun = if list.len() == 1 {
                "provider"
            } else {
                "providers"
            };
            CheckResult {
                id: CheckId::ConnectedProviders,
                status: CheckStatus::Pass,
                observed: format!("{} ({preview})", list.len()),
                target,
                detail: format!("{} connected {noun}", list.len()),
            }
        }
    }
}

fn eval_schedule_store(probe: &ScheduleStoreProbe) -> CheckResult {
    let target = "intact".to_owned();
    match probe {
        ScheduleStoreProbe::Unknown => CheckResult {
            id: CheckId::ScheduleStore,
            status: CheckStatus::Unknown,
            observed: UNKNOWN_LABEL.to_owned(),
            target,
            detail: "schedule store probe unread".to_owned(),
        },
        ScheduleStoreProbe::Intact { job_count } => {
            let observed = match job_count {
                Some(1) => "intact (1 job)".to_owned(),
                Some(n) => format!("intact ({n} jobs)"),
                None => format!("intact (jobs: {UNKNOWN_LABEL})"),
            };
            CheckResult {
                id: CheckId::ScheduleStore,
                status: CheckStatus::Pass,
                observed,
                target,
                detail: "schedule store verified intact".to_owned(),
            }
        }
        ScheduleStoreProbe::Missing => CheckResult {
            id: CheckId::ScheduleStore,
            status: CheckStatus::Warn,
            observed: "missing".to_owned(),
            target,
            detail: "schedule store file not initialized".to_owned(),
        },
        ScheduleStoreProbe::Corrupt { reason } => CheckResult {
            id: CheckId::ScheduleStore,
            status: CheckStatus::Fail,
            observed: "corrupt".to_owned(),
            target,
            detail: match reason {
                Some(r) => format!("schedule store integrity failed: {r}"),
                None => "schedule store integrity check failed".to_owned(),
            },
        },
    }
}

fn eval_rag_index(probe: RagIndexProbe, max_bytes: Option<u64>) -> CheckResult {
    let target = match max_bytes {
        Some(limit) => format!("<= {}", format_size_bytes(limit)),
        None => "observed".to_owned(),
    };
    let counts_suffix = format_rag_counts(probe.file_count, probe.chunk_count);

    match probe.size_bytes {
        None => {
            let observed = match counts_suffix {
                Some(counts) => format!("{UNKNOWN_LABEL} ({counts})"),
                None => UNKNOWN_LABEL.to_owned(),
            };
            CheckResult {
                id: CheckId::RagIndex,
                status: CheckStatus::Unknown,
                observed,
                target,
                detail: "RAG index size probe unread".to_owned(),
            }
        }
        Some(bytes) => {
            let size_text = format_size_bytes(bytes);
            let observed = match counts_suffix {
                Some(counts) => format!("{size_text} ({counts})"),
                None => size_text,
            };
            match max_bytes {
                Some(limit) if bytes > limit => CheckResult {
                    id: CheckId::RagIndex,
                    status: CheckStatus::Warn,
                    observed,
                    target,
                    detail: format!(
                        "RAG index exceeds advisory {} budget by {}",
                        format_size_bytes(limit),
                        format_size_bytes(bytes - limit)
                    ),
                },
                Some(limit) => CheckResult {
                    id: CheckId::RagIndex,
                    status: CheckStatus::Pass,
                    observed,
                    target,
                    detail: format!(
                        "RAG index within advisory {} budget",
                        format_size_bytes(limit)
                    ),
                },
                None => CheckResult {
                    id: CheckId::RagIndex,
                    status: CheckStatus::Pass,
                    observed,
                    target,
                    detail: "RAG index size observed".to_owned(),
                },
            }
        }
    }
}

fn format_rag_counts(file_count: Option<u64>, chunk_count: Option<u64>) -> Option<String> {
    if file_count.is_none() && chunk_count.is_none() {
        return None;
    }
    let files = match file_count {
        Some(n) => n.to_string(),
        None => UNKNOWN_LABEL.to_owned(),
    };
    let chunks = match chunk_count {
        Some(n) => n.to_string(),
        None => UNKNOWN_LABEL.to_owned(),
    };
    Some(format!("files: {files}, chunks: {chunks}"))
}

fn normalize_non_negative_f64(value: Option<f64>) -> Option<f64> {
    value.and_then(|v| {
        if v.is_finite() && v >= 0.0 {
            Some(if v == 0.0 { 0.0 } else { v })
        } else {
            None
        }
    })
}

fn normalize_providers(raw: &[String]) -> Vec<String> {
    let mut unique = BTreeSet::new();
    for entry in raw {
        if let Some(clean) = sanitize_optional_text(Some(entry.as_str())) {
            unique.insert(clean);
        }
    }
    unique.into_iter().collect()
}

fn sanitize_optional_text(raw: Option<&str>) -> Option<String> {
    let text = raw?;
    let clean = sanitize_cell(text);
    if clean.is_empty() { None } else { Some(clean) }
}

/// Replaces control characters (including CR/LF/TAB/ESC) with spaces and trims.
fn sanitize_cell(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_space = false;
    for ch in text.chars() {
        if ch.is_control() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = ch == ' ';
        }
    }
    out.trim().to_owned()
}

fn bytes_to_mb(bytes: u64) -> f64 {
    bytes as f64 / BYTES_PER_MB as f64
}

fn format_size_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;
    const TIB: u64 = 1024 * GIB;

    if bytes < KIB {
        format!("{bytes} B")
    } else if bytes < MIB {
        format!("{:.2} KB", bytes as f64 / KIB as f64)
    } else if bytes < GIB {
        format!("{:.2} MB", bytes as f64 / MIB as f64)
    } else if bytes < TIB {
        format!("{:.2} GB", bytes as f64 / GIB as f64)
    } else {
        format!("{:.2} TB", bytes as f64 / TIB as f64)
    }
}

fn write_table_row(out: &mut String, cols: &[&str; 5], widths: &[usize; 4]) {
    for idx in 0..4 {
        out.push_str(cols[idx]);
        let pad = widths[idx].saturating_sub(cols[idx].chars().count());
        for _ in 0..pad {
            out.push(' ');
        }
        out.push_str("  ");
    }
    out.push_str(cols[4]);
    out.push('\n');
}

fn push_json_opt_u64_or_unknown(out: &mut String, value: Option<u64>) {
    match value {
        Some(n) => {
            let _ = write!(out, "{n}");
        }
        None => push_json_string(out, UNKNOWN_LABEL),
    }
}

fn push_json_opt_f64_or_unknown(out: &mut String, value: Option<f64>) {
    match value.filter(|v| v.is_finite()) {
        Some(v) => push_json_f64(out, v),
        None => push_json_string(out, UNKNOWN_LABEL),
    }
}

fn push_json_f64(out: &mut String, value: f64) {
    let canonical = if value == 0.0 { 0.0 } else { value };
    let mut rendered = format!("{canonical}");
    if !rendered.contains('.') {
        rendered.push_str(".0");
    }
    out.push_str(&rendered);
}

fn push_json_string(out: &mut String, value: &str) {
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn healthy_probe() -> HeadlessDoctorProbe {
        HeadlessDoctorProbe {
            daemon_rss_bytes: Some(11 * BYTES_PER_MB + 512 * 1024),
            idle_cpu_pct: Some(0.4),
            tailscale_serve: TailscaleServeProbe::Active {
                endpoint: Some("https://fw-host.example.org".to_owned()),
            },
            connected_providers: Some(vec!["codex".to_owned(), "claude".to_owned()]),
            schedule_store: ScheduleStoreProbe::Intact { job_count: Some(3) },
            rag_index: RagIndexProbe {
                size_bytes: Some(4 * BYTES_PER_MB),
                file_count: Some(42),
                chunk_count: Some(310),
            },
        }
    }

    #[test]
    fn default_probe_reports_unknown_for_every_unread_metric_never_zero() {
        let report = HeadlessDoctorReport::evaluate(&HeadlessDoctorProbe::default());

        assert_eq!(report.schema, SCHEMA_VERSION);
        assert_eq!(report.overall, OverallHealth::Unknown);
        assert!(!report.is_healthy());
        assert!(!report.has_failures());
        assert!(report.has_unknowns());
        assert_eq!(
            report.summary,
            ReportSummary {
                pass: 0,
                warn: 0,
                fail: 0,
                unknown: 6,
            }
        );
        assert_eq!(report.checks.len(), 6);
        for check in &report.checks {
            assert_eq!(check.status, CheckStatus::Unknown);
            assert_eq!(check.observed, "unknown");
        }

        let json_text = report.render_json();
        let parsed: Value = serde_json::from_str(&json_text).expect("valid JSON");
        assert_eq!(parsed["schema"], SCHEMA_VERSION);
        assert_eq!(parsed["overall"], "unknown");
        assert_eq!(parsed["summary"]["unknown"], 6);
        assert_eq!(parsed["metrics"]["daemon_rss_bytes"], "unknown");
        assert_eq!(parsed["metrics"]["daemon_rss_mb"], "unknown");
        assert_eq!(parsed["metrics"]["idle_cpu_pct"], "unknown");
        assert_eq!(parsed["metrics"]["tailscale_serve"]["state"], "unknown");
        assert_eq!(parsed["metrics"]["connected_providers"]["count"], "unknown");
        assert_eq!(
            parsed["metrics"]["connected_providers"]["providers"],
            "unknown"
        );
        assert_eq!(parsed["metrics"]["schedule_store"]["state"], "unknown");
        assert_eq!(parsed["metrics"]["schedule_store"]["job_count"], "unknown");
        assert_eq!(parsed["metrics"]["rag_index"]["size_bytes"], "unknown");
        assert_eq!(parsed["metrics"]["rag_index"]["file_count"], "unknown");
        assert_eq!(parsed["metrics"]["rag_index"]["chunk_count"], "unknown");

        let table = report.render_table();
        assert!(table.contains("Overall: UNKNOWN (0 pass, 0 warn, 0 fail, 6 unknown)"));
        assert!(table.contains("fw-daemon RSS"));
        assert!(table.contains("UNKNOWN"));
        assert!(!table.contains("0.00 MB"));
        assert!(!table.contains("0.00%"));
    }

    #[test]
    fn healthy_probe_passes_all_checks_and_renders_deterministic_table_and_json() {
        let report = HeadlessDoctorReport::evaluate(&healthy_probe());

        assert_eq!(report.overall, OverallHealth::Healthy);
        assert!(report.is_healthy());
        assert!(!report.has_failures());
        assert!(!report.has_unknowns());
        assert_eq!(report.summary.pass, 6);
        assert_eq!(
            report.metrics.connected_providers.as_deref(),
            Some(&["claude".to_owned(), "codex".to_owned()][..])
        );

        let table = report.render_table();
        assert_eq!(format!("{report}"), table);
        assert!(table.contains("Fleet Watch Headless Doctor (fleet-watch.headless-doctor/1)"));
        assert!(table.contains("Overall: HEALTHY (6 pass, 0 warn, 0 fail, 0 unknown)"));
        assert!(table.contains("11.50 MB"));
        assert!(table.contains("<= 15.00 MB"));
        assert!(table.contains("0.40%"));
        assert!(table.contains("<= 1.00%"));
        assert!(table.contains("active (https://fw-host.example.org)"));
        assert!(table.contains("2 (claude, codex)"));
        assert!(table.contains("intact (3 jobs)"));
        assert!(table.contains("4.00 MB (files: 42, chunks: 310)"));
        for line in table.lines() {
            assert!(
                !line.ends_with(' '),
                "trailing whitespace in line: {line:?}"
            );
        }

        let parsed: Value = serde_json::from_str(&report.render_json()).expect("valid JSON");
        assert_eq!(parsed["overall"], "healthy");
        assert_eq!(
            parsed["metrics"]["daemon_rss_bytes"],
            11 * BYTES_PER_MB + 512 * 1024
        );
        assert_eq!(parsed["metrics"]["daemon_rss_mb"], 11.5);
        assert_eq!(parsed["metrics"]["idle_cpu_pct"], 0.4);
        assert_eq!(parsed["metrics"]["tailscale_serve"]["state"], "active");
        assert_eq!(
            parsed["metrics"]["tailscale_serve"]["endpoint"],
            "https://fw-host.example.org"
        );
        assert_eq!(parsed["metrics"]["connected_providers"]["count"], 2);
        assert_eq!(
            parsed["metrics"]["connected_providers"]["providers"],
            serde_json::json!(["claude", "codex"])
        );
        assert_eq!(parsed["metrics"]["schedule_store"]["state"], "intact");
        assert_eq!(parsed["metrics"]["schedule_store"]["job_count"], 3);
        assert_eq!(
            parsed["metrics"]["rag_index"]["size_bytes"],
            4 * BYTES_PER_MB
        );
        assert_eq!(parsed["metrics"]["rag_index"]["file_count"], 42);
        assert_eq!(parsed["metrics"]["rag_index"]["chunk_count"], 310);
        assert_eq!(parsed["checks"].as_array().map(Vec::len), Some(6));
    }

    #[test]
    fn rss_and_idle_cpu_target_boundaries_are_exact() {
        let mut probe = healthy_probe();
        probe.daemon_rss_bytes = Some(SMART_GLASSES_RSS_TARGET_BYTES);
        probe.idle_cpu_pct = Some(IDLE_CPU_TARGET_PCT);
        let at_limit = HeadlessDoctorReport::evaluate(&probe);
        assert_eq!(
            at_limit.check(CheckId::DaemonRss).map(|c| c.status),
            Some(CheckStatus::Pass)
        );
        assert_eq!(
            at_limit.check(CheckId::IdleCpu).map(|c| c.status),
            Some(CheckStatus::Pass)
        );
        assert_eq!(at_limit.overall, OverallHealth::Healthy);

        probe.daemon_rss_bytes = Some(SMART_GLASSES_RSS_TARGET_BYTES + 1);
        probe.idle_cpu_pct = Some(1.004);
        let over_limit = HeadlessDoctorReport::evaluate(&probe);
        let rss = over_limit.check(CheckId::DaemonRss).expect("rss check");
        let cpu = over_limit.check(CheckId::IdleCpu).expect("cpu check");
        assert_eq!(rss.status, CheckStatus::Fail);
        assert!(rss.detail.contains("by 1 B"));
        assert_eq!(cpu.status, CheckStatus::Fail);
        assert_eq!(cpu.observed, "1.0040%");
        assert_eq!(over_limit.overall, OverallHealth::Unhealthy);
        assert!(over_limit.has_failures());
    }

    #[test]
    fn non_finite_and_negative_idle_cpu_normalize_to_unknown_not_zero() {
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.01] {
            let mut probe = healthy_probe();
            probe.idle_cpu_pct = Some(bad);
            let report = HeadlessDoctorReport::evaluate(&probe);
            let cpu = report.check(CheckId::IdleCpu).expect("cpu check");
            assert_eq!(cpu.status, CheckStatus::Unknown);
            assert_eq!(cpu.observed, "unknown");
            assert_eq!(report.metrics.idle_cpu_pct, None);
            assert_eq!(report.overall, OverallHealth::Degraded);

            let parsed: Value = serde_json::from_str(&report.render_json()).expect("valid JSON");
            assert_eq!(parsed["metrics"]["idle_cpu_pct"], "unknown");
        }

        let mut neg_zero = healthy_probe();
        neg_zero.idle_cpu_pct = Some(-0.0);
        let report = HeadlessDoctorReport::evaluate(&neg_zero);
        assert_eq!(report.metrics.idle_cpu_pct, Some(0.0));
        assert_eq!(
            report.check(CheckId::IdleCpu).map(|c| c.status),
            Some(CheckStatus::Pass)
        );
        let parsed: Value = serde_json::from_str(&report.render_json()).expect("valid JSON");
        assert_eq!(parsed["metrics"]["idle_cpu_pct"], 0.0);
    }

    #[test]
    fn explicit_zero_observations_remain_distinct_from_unknown() {
        let probe = HeadlessDoctorProbe {
            daemon_rss_bytes: Some(0),
            idle_cpu_pct: Some(0.0),
            tailscale_serve: TailscaleServeProbe::Disabled,
            connected_providers: Some(Vec::new()),
            schedule_store: ScheduleStoreProbe::Intact { job_count: Some(0) },
            rag_index: RagIndexProbe {
                size_bytes: Some(0),
                file_count: Some(0),
                chunk_count: Some(0),
            },
        };
        let report = HeadlessDoctorReport::evaluate(&probe);
        assert_eq!(report.overall, OverallHealth::Degraded);
        assert_eq!(report.summary.unknown, 0);
        assert_eq!(report.summary.warn, 2);
        assert_eq!(report.summary.pass, 4);

        let providers = report
            .check(CheckId::ConnectedProviders)
            .expect("providers check");
        assert_eq!(providers.status, CheckStatus::Warn);
        assert_eq!(providers.observed, "0");

        let rag = report.check(CheckId::RagIndex).expect("rag check");
        assert_eq!(rag.status, CheckStatus::Pass);
        assert_eq!(rag.observed, "0 B (files: 0, chunks: 0)");

        let parsed: Value = serde_json::from_str(&report.render_json()).expect("valid JSON");
        assert_eq!(parsed["metrics"]["connected_providers"]["count"], 0);
        assert_eq!(
            parsed["metrics"]["connected_providers"]["providers"],
            serde_json::json!([])
        );
        assert_eq!(parsed["metrics"]["schedule_store"]["job_count"], 0);
        assert_eq!(parsed["metrics"]["rag_index"]["size_bytes"], 0);
        assert_eq!(parsed["metrics"]["rag_index"]["file_count"], 0);
        assert_eq!(parsed["metrics"]["rag_index"]["chunk_count"], 0);
    }

    #[test]
    fn partial_rag_and_schedule_probes_mark_missing_subfields_unknown() {
        let mut probe = healthy_probe();
        probe.schedule_store = ScheduleStoreProbe::Intact { job_count: None };
        probe.rag_index = RagIndexProbe {
            size_bytes: None,
            file_count: Some(12),
            chunk_count: None,
        };

        let report = HeadlessDoctorReport::evaluate(&probe);
        assert_eq!(report.overall, OverallHealth::Degraded);
        let sched = report
            .check(CheckId::ScheduleStore)
            .expect("schedule check");
        assert_eq!(sched.status, CheckStatus::Pass);
        assert_eq!(sched.observed, "intact (jobs: unknown)");

        let rag = report.check(CheckId::RagIndex).expect("rag check");
        assert_eq!(rag.status, CheckStatus::Unknown);
        assert_eq!(rag.observed, "unknown (files: 12, chunks: unknown)");

        let parsed: Value = serde_json::from_str(&report.render_json()).expect("valid JSON");
        assert_eq!(parsed["metrics"]["schedule_store"]["job_count"], "unknown");
        assert_eq!(parsed["metrics"]["rag_index"]["size_bytes"], "unknown");
        assert_eq!(parsed["metrics"]["rag_index"]["file_count"], 12);
        assert_eq!(parsed["metrics"]["rag_index"]["chunk_count"], "unknown");
    }

    #[test]
    fn corrupt_schedule_store_and_unreachable_tailscale_fail_with_sanitized_json() {
        let mut probe = healthy_probe();
        probe.tailscale_serve = TailscaleServeProbe::Unreachable {
            reason: Some("dial \"tailscaled\"\nfailed\t\\err\x07".to_owned()),
        };
        probe.schedule_store = ScheduleStoreProbe::Corrupt {
            reason: Some("bad checksum\r\nin schedules.json".to_owned()),
        };

        let report = HeadlessDoctorReport::evaluate(&probe);
        assert_eq!(report.overall, OverallHealth::Unhealthy);
        assert_eq!(report.summary.fail, 2);

        let ts = report
            .check(CheckId::TailscaleServe)
            .expect("tailscale check");
        assert_eq!(ts.status, CheckStatus::Fail);
        assert!(!ts.detail.contains('\n'));
        assert!(!ts.detail.contains('\x07'));

        let sched = report
            .check(CheckId::ScheduleStore)
            .expect("schedule check");
        assert_eq!(sched.status, CheckStatus::Fail);
        assert!(!sched.detail.contains('\r'));

        let parsed: Value = serde_json::from_str(&report.render_json()).expect("valid JSON");
        assert_eq!(parsed["overall"], "unhealthy");
        assert_eq!(parsed["metrics"]["tailscale_serve"]["state"], "unreachable");
        assert_eq!(
            parsed["metrics"]["tailscale_serve"]["reason"],
            "dial \"tailscaled\" failed \\err"
        );
        assert_eq!(parsed["metrics"]["schedule_store"]["state"], "corrupt");
        assert_eq!(parsed["metrics"]["schedule_store"]["job_count"], "unknown");
        assert_eq!(
            parsed["metrics"]["schedule_store"]["reason"],
            "bad checksum in schedules.json"
        );
    }

    #[test]
    fn providers_are_trimmed_deduplicated_sorted_and_capped_in_table_preview() {
        let mut probe = healthy_probe();
        probe.connected_providers = Some(vec![
            "  gemini ".to_owned(),
            "claude".to_owned(),
            " ".to_owned(),
            "codex".to_owned(),
            "claude".to_owned(),
            "antigravity".to_owned(),
            "zai".to_owned(),
        ]);

        let report = HeadlessDoctorReport::evaluate(&probe);
        assert_eq!(
            report.metrics.connected_providers.as_deref(),
            Some(
                &[
                    "antigravity".to_owned(),
                    "claude".to_owned(),
                    "codex".to_owned(),
                    "gemini".to_owned(),
                    "zai".to_owned(),
                ][..]
            )
        );
        let check = report
            .check(CheckId::ConnectedProviders)
            .expect("providers check");
        assert_eq!(check.status, CheckStatus::Pass);
        assert_eq!(
            check.observed,
            "5 (antigravity, claude, codex, gemini, +1 more)"
        );

        let parsed: Value = serde_json::from_str(&report.render_json()).expect("valid JSON");
        assert_eq!(parsed["metrics"]["connected_providers"]["count"], 5);
        assert_eq!(
            parsed["metrics"]["connected_providers"]["providers"],
            serde_json::json!(["antigravity", "claude", "codex", "gemini", "zai"])
        );
    }

    #[test]
    fn custom_targets_and_invalid_target_fallbacks_work() {
        let probe = healthy_probe();
        let report = HeadlessDoctorReport::evaluate_with_targets(
            &probe,
            HeadlessDoctorTargets {
                rss_target_bytes: 0,
                idle_cpu_target_pct: f64::NAN,
                rag_index_max_bytes: Some(2 * BYTES_PER_MB),
            },
        );

        assert_eq!(
            report.targets.rss_target_bytes,
            SMART_GLASSES_RSS_TARGET_BYTES
        );
        assert_eq!(report.targets.idle_cpu_target_pct, IDLE_CPU_TARGET_PCT);
        assert_eq!(report.targets.rag_index_max_bytes, Some(2 * BYTES_PER_MB));

        let rag = report.check(CheckId::RagIndex).expect("rag check");
        assert_eq!(rag.status, CheckStatus::Warn);
        assert!(rag.detail.contains("by 2.00 MB"));
        assert_eq!(report.overall, OverallHealth::Degraded);

        let parsed: Value = serde_json::from_str(&report.render_json()).expect("valid JSON");
        assert_eq!(
            parsed["targets"]["daemon_rss_bytes"],
            SMART_GLASSES_RSS_TARGET_BYTES
        );
        assert_eq!(parsed["targets"]["idle_cpu_pct"], 1.0);
        assert_eq!(parsed["targets"]["rag_index_max_bytes"], 2 * BYTES_PER_MB);
    }

    #[test]
    fn missing_schedule_store_active_tailscale_without_endpoint_and_rag_within_budget() {
        let probe = HeadlessDoctorProbe {
            daemon_rss_bytes: Some(8 * BYTES_PER_MB),
            idle_cpu_pct: Some(0.25),
            tailscale_serve: TailscaleServeProbe::Active {
                endpoint: Some("  \t\n ".to_owned()),
            },
            connected_providers: Some(vec!["claude".to_owned()]),
            schedule_store: ScheduleStoreProbe::Missing,
            rag_index: RagIndexProbe {
                size_bytes: Some(512 * 1024),
                file_count: None,
                chunk_count: None,
            },
        };

        let report = HeadlessDoctorReport::evaluate_with_targets(
            &probe,
            HeadlessDoctorTargets {
                rag_index_max_bytes: Some(2 * BYTES_PER_MB),
                ..HeadlessDoctorTargets::default()
            },
        );
        assert_eq!(report.overall, OverallHealth::Degraded);
        assert_eq!(report.summary.pass, 5);
        assert_eq!(report.summary.warn, 1);

        let ts = report
            .check(CheckId::TailscaleServe)
            .expect("tailscale check");
        assert_eq!(ts.status, CheckStatus::Pass);
        assert_eq!(ts.observed, "active");

        let sched = report
            .check(CheckId::ScheduleStore)
            .expect("schedule check");
        assert_eq!(sched.status, CheckStatus::Warn);
        assert_eq!(sched.observed, "missing");

        let rag = report.check(CheckId::RagIndex).expect("rag check");
        assert_eq!(rag.status, CheckStatus::Pass);
        assert_eq!(rag.observed, "512.00 KB");
        assert_eq!(rag.target, "<= 2.00 MB");

        let parsed: Value = serde_json::from_str(&report.render_json()).expect("valid JSON");
        assert_eq!(parsed["metrics"]["tailscale_serve"]["state"], "active");
        assert_eq!(parsed["metrics"]["tailscale_serve"]["endpoint"], "unknown");
        assert_eq!(parsed["metrics"]["schedule_store"]["state"], "missing");
        assert_eq!(parsed["metrics"]["schedule_store"]["job_count"], "unknown");
        assert_eq!(parsed["metrics"]["rag_index"]["size_bytes"], 512 * 1024);
        assert_eq!(parsed["metrics"]["rag_index"]["file_count"], "unknown");
        assert_eq!(parsed["metrics"]["rag_index"]["chunk_count"], "unknown");
    }

    #[test]
    fn json_string_escaper_roundtrips_control_chars_and_unicode() {
        let raw = "a\"b\\c\u{0000}\u{0008}\u{000C}\n\r\t\u{001b}[31m日本語";
        let mut encoded = String::new();
        push_json_string(&mut encoded, raw);
        let decoded: String = serde_json::from_str(&encoded).expect("valid JSON string");
        assert_eq!(decoded, raw);
    }
}
