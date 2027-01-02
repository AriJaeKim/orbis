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
use std::fmt;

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
pub(super) const MAX_INLINE_PROVIDERS: usize = 4;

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

    pub(super) fn normalized(&self) -> Self {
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

    pub(super) fn normalized(&self) -> Self {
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
    pub(super) fn sanitized(self) -> Self {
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

mod probes;
mod report;

pub use report::HeadlessDoctorReport;

use probes::{bytes_to_mb, normalize_non_negative_f64, sanitize_optional_text};

#[cfg(test)]
mod tests;
