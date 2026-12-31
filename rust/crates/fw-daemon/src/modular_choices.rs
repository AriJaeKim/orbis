//! Modular RAG engine selector and curated improvement/autopilot loop catalog.
//!
//! Persists two schema-versioned JSON configs atomically inside `<state_dir>` using
//! [`crate::storage`] no-reparse / no-follow guards:
//! - `<state_dir>/rag-engine.json` backing `GET` / `HEAD` / `POST /v1/rag/engine`
//! - `<state_dir>/loops-config.json` backing `GET` / `HEAD /v1/loops/catalog` and
//!   `POST /v1/loops/toggle`
//!
//! Corrupt or redirected stores fail closed with [`ModularChoicesError::StoreUnavailable`]
//! (HTTP `503`) and are never overwritten.
#![forbid(unsafe_code)]

mod api;
mod prompts;
use crate::rag_config as rag;
mod store;
#[cfg(test)]
mod tests;

pub(crate) use api::{respond_loops_catalog, respond_loops_toggle, respond_rag_engine};
use prompts::*;
pub use rag::*;
pub use store::ModularChoicesStore;

use crate::oss_harvest::{OSS_HARVEST_CRON_UTC, OSS_HARVEST_ID, OSS_HARVEST_PROMPT};
use crate::schedules::{MAX_INTERVAL_SECS, MIN_INTERVAL_SECS, ParsedCron, ScheduleCadence};
use crate::toggles::validate_provider_key;
use fw_core::{
    json::{Limits, parse_strict},
    secrets::looks_like_raw_secret,
};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;

/// Route path for reading and updating the selected RAG engine.
pub const RAG_ENGINE_PATH: &str = "/v1/rag/engine";
/// Route path for listing the curated improvement and 24/7 autopilot loop catalog.
pub const LOOPS_CATALOG_PATH: &str = "/v1/loops/catalog";
/// Route path for toggling and overriding a catalog loop's enabled state, cadence, or provider.
pub const LOOPS_TOGGLE_PATH: &str = "/v1/loops/toggle";

/// Persisted file name for the RAG engine configuration inside `<state_dir>`.
pub const RAG_ENGINE_FILE_NAME: &str = "rag-engine.json";
/// Persisted file name for loop overrides inside `<state_dir>`.
pub const LOOPS_CONFIG_FILE_NAME: &str = "loops-config.json";

/// Current persisted schema version for `rag-engine.json` and `loops-config.json`.
pub use crate::rag_config::MODULAR_CHOICES_SCHEMA_VERSION;
/// Upper bound on `POST /v1/rag/engine` request bodies (4 KiB).
pub const MAX_RAG_ENGINE_BODY_BYTES: usize = 4 * 1024;
/// Upper bound on persisted `rag-engine.json` file size (16 KiB).
pub const MAX_RAG_ENGINE_FILE_BYTES: usize = 16 * 1024;
/// Upper bound on `POST /v1/loops/toggle` request bodies (4 KiB).
// Allow JSON escaping of the full prompt and the rest of the editor fields.
pub const MAX_LOOPS_TOGGLE_BODY_BYTES: usize = 56 * 1024;
/// Upper bound on persisted `loops-config.json` file size (32 KiB).
// Each catalog entry can have its own bounded prompt override.
pub const MAX_LOOPS_CONFIG_FILE_BYTES: usize = 768 * 1024;
/// Upper bound on validated external HTTP RAG endpoint URLs.
pub use crate::rag_config::MAX_EXTERNAL_URL_LEN;
/// Upper bound on loop cadence expressions (5-field cron or shorthand interval).
pub const MAX_CADENCE_LEN: usize = 64;

const SECONDS_PER_MINUTE: u64 = 60;
const SECONDS_PER_HOUR: u64 = 3600;
const SECONDS_PER_DAY: u64 = 86_400;

pub use fw_contract::work::LoopCategory;

/// Static definition of a curated loop in the catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoopCatalogSpec {
    pub id: &'static str,
    pub category: LoopCategory,
    pub name: &'static str,
    pub description: &'static str,
    pub default_prompt: &'static str,
    pub default_enabled: bool,
    pub default_cadence: &'static str,
    pub default_provider: &'static str,
}

pub(crate) const CALIBRATION_ID: &str = "model-capability-calibration";
const CALIBRATION_CRON_UTC: &str = "0 4 */3 * *";

const AUDITOR_ID: &str = "design_cohesiveness_auditor";

pub(crate) const POLYMATH_ID: &str = "polymath_investigation";
/// Daily at 03:30 UTC (off-peak), ahead of the 04:00 calibration and 07:00 digest loops.
const POLYMATH_CRON_UTC: &str = "30 3 * * *";
/// Non-overridable guardrail the scheduler always prepends to `polymath_investigation`
/// dispatch prompts, so a custom prompt cannot drop the read-only advisory contract.
pub(crate) const POLYMATH_GUARDRAIL: &str = concat!(
    "Polymath guardrail (cannot be overridden): this is a read-only advisory investigation; ",
    "never edit files, open or merge PRs, deploy, or approve your own proposals; ",
    "file at most 3 proposals.",
);

pub(crate) const WORKTREE_CLEANUP_ID: &str = "worktree_cleanup";
pub(crate) const WORKTREE_GUARDRAIL: &str = concat!(
    "Non-overridable: advisory only. Never modify, prune or delete worktrees, files or ",
    "branches. Cleanup requires separate explicit user approval.",
);
pub(crate) const CALIBRATION_GUARDRAIL: &str = concat!(
    "Non-overridable: read-only local evidence only. Require RAM < 90%. Stop with ",
    "replan_required if stall_count >= 2. No paid probes, external requests or file ",
    "edits. Only the daemon may save the calibration snapshot.",
);

/// Curated Fleet Watch loop catalog split into Improvement Loops and 24/7 Autopilot Loops.
pub const LOOP_CATALOG: &[LoopCatalogSpec] = &[
    // Improvement Loops (`category: "improvement"`)
    LoopCatalogSpec {
        id: AUDITOR_ID,
        default_prompt: AUDITOR_PROMPT,
        category: LoopCategory::Improvement,
        name: "Design Cohesiveness & Ways-of-Working Auditor",
        description: "Checks recent changes against Orbis engineering and design rules.",
        default_enabled: false,
        default_cadence: "0 */6 * * *",
        default_provider: "auto",
    },
    LoopCatalogSpec {
        id: "ui_design_guide",
        default_prompt: UI_DESIGN_GUIDE_PROMPT,
        category: LoopCategory::Improvement,
        name: "UI Design Guide",
        description: "Audits UI styling, accessibility contrast, and layout responsiveness against docs/ui-design-guide.md.",
        default_enabled: false,
        default_cadence: "0 */2 * * *",
        default_provider: "auto",
    },
    LoopCatalogSpec {
        id: "smart_glasses_perf",
        default_prompt: SMART_GLASSES_PERF_PROMPT,
        category: LoopCategory::Improvement,
        name: "Smart-Glasses Performance",
        description: "Tracks low-RAM memory footprint, binary size, and mobile/smart-glasses latency budgets.",
        default_enabled: false,
        default_cadence: "0 */4 * * *",
        default_provider: "auto",
    },
    LoopCatalogSpec {
        id: "rag_quality",
        default_prompt: RAG_QUALITY_PROMPT,
        category: LoopCategory::Improvement,
        name: "RAG Quality",
        description: "Evaluates hybrid and compact retrieval recall, index freshness, and snippet grounding quality.",
        default_enabled: false,
        default_cadence: "0 */3 * * *",
        default_provider: "auto",
    },
    LoopCatalogSpec {
        id: "docs_links_hygiene",
        default_prompt: DOCS_LINKS_HYGIENE_PROMPT,
        category: LoopCategory::Improvement,
        name: "Docs & Links Hygiene",
        description: "Verifies documentation cross-links, field guides, and stale reference cleanup.",
        default_enabled: false,
        default_cadence: "0 */6 * * *",
        default_provider: "auto",
    },
    LoopCatalogSpec {
        id: "oss_privacy_security",
        default_prompt: OSS_PRIVACY_SECURITY_PROMPT,
        category: LoopCategory::Improvement,
        name: "OSS Privacy & Security",
        description: "Scans for credential leaks, host-specific paths, unsafe blocks, and OSS licensing invariants.",
        default_enabled: false,
        default_cadence: "0 */6 * * *",
        default_provider: "auto",
    },
    LoopCatalogSpec {
        id: "competitor_parity",
        default_prompt: COMPETITOR_PARITY_PROMPT,
        category: LoopCategory::Improvement,
        name: "Competitor Parity",
        description: "Compares token-efficiency features and workflow capabilities against external tooling.",
        default_enabled: false,
        default_cadence: "0 */12 * * *",
        default_provider: "auto",
    },
    LoopCatalogSpec {
        id: OSS_HARVEST_ID,
        default_prompt: OSS_HARVEST_PROMPT,
        category: LoopCategory::Improvement,
        name: "OSS Competitor & Ecosystem Harvest",
        description: "Weekly read-only watch of open-source competitors for permissively licensed code or crates Orbis can adopt.",
        default_enabled: false,
        default_cadence: OSS_HARVEST_CRON_UTC,
        default_provider: "auto",
    },
    LoopCatalogSpec {
        id: POLYMATH_ID,
        default_prompt: POLYMATH_PROMPT,
        category: LoopCategory::Improvement,
        name: "Polymath Investigation",
        description: "Reads your enabled Polymath Packs against the architecture map and feature catalog, then files bounded, advisory improvement proposals.",
        default_enabled: false,
        default_cadence: POLYMATH_CRON_UTC,
        default_provider: "auto",
    },
    // 24/7 Autopilot Loops (`category: "autopilot"`)
    LoopCatalogSpec {
        id: "dispatch_queue_tick",
        default_prompt: DISPATCH_QUEUE_TICK_PROMPT,
        category: LoopCategory::Autopilot,
        name: "Dispatch Queue Tick",
        description: "Reviews gate eligibility and recommends queue changes within provider caps.",
        default_enabled: true,
        default_cadence: "*/5 * * * *",
        default_provider: "auto",
    },
    LoopCatalogSpec {
        id: "daemon_meter_health",
        default_prompt: DAEMON_METER_HEALTH_PROMPT,
        category: LoopCategory::Autopilot,
        name: "Daemon & Meter Health",
        description: "Verifies daemon loopback responsiveness, snapshot freshness, and meter polling health.",
        default_enabled: true,
        default_cadence: "*/10 * * * *",
        default_provider: "auto",
    },
    LoopCatalogSpec {
        id: WORKTREE_CLEANUP_ID,
        default_prompt: WORKTREE_CLEANUP_PROMPT,
        category: LoopCategory::Autopilot,
        name: "Worktree Cleanup",
        description: "Reports stale merged worktrees for review without modifying them.",
        default_enabled: false,
        default_cadence: "0 */6 * * *",
        default_provider: "auto",
    },
    LoopCatalogSpec {
        id: "disk_grants_guard",
        default_prompt: DISK_GRANTS_GUARD_PROMPT,
        category: LoopCategory::Autopilot,
        name: "Disk & Grants Guard",
        description: "Checks disk headroom, committed RAM thresholds, and standing grant SHA-256 integrity.",
        default_enabled: true,
        default_cadence: "0 */1 * * *",
        default_provider: "auto",
    },
    LoopCatalogSpec {
        id: "morning_review_digest",
        default_prompt: MORNING_REVIEW_DIGEST_PROMPT,
        category: LoopCategory::Autopilot,
        name: "Morning Review Digest",
        description: "Compiles overnight gate receipts, merged changes, and open action items for daily review.",
        default_enabled: false,
        default_cadence: "0 7 * * *",
        default_provider: "auto",
    },
    LoopCatalogSpec {
        id: CALIBRATION_ID,
        default_prompt: CALIBRATION_PROMPT,
        category: LoopCategory::Autopilot,
        name: "Model Capability & Auto-Mode Calibration",
        description: "Checks recent results and new models to keep Auto Mode rankings current.",
        default_enabled: false,
        default_cadence: CALIBRATION_CRON_UTC,
        default_provider: "auto",
    },
    LoopCatalogSpec {
        id: "online_research",
        default_prompt: ONLINE_RESEARCH_PROMPT,
        category: LoopCategory::Autopilot,
        name: "Online Research",
        description: "Runs deduplicated scheduled research ticks for active engineering priorities.",
        default_enabled: false,
        default_cadence: "0 */4 * * *",
        default_provider: "auto",
    },
];

/// Look up a curated loop spec by ID.
#[must_use]
pub fn find_catalog_loop(id: &str) -> Option<&'static LoopCatalogSpec> {
    LOOP_CATALOG.iter().find(|spec| spec.id == id)
}

/// Parse a validated loop cadence string (`<n><s|m|h|d>` or 5-field UTC cron)
/// into a [`ScheduleCadence`].
pub fn parse_loop_cadence(value: &str) -> Result<ScheduleCadence, ModularChoicesError> {
    if !(1..=MAX_CADENCE_LEN).contains(&value.len())
        || value != value.trim()
        || value.bytes().any(|b| !b.is_ascii() || b.is_ascii_control())
    {
        return Err(ModularChoicesError::InvalidInput("invalid_cadence"));
    }
    if let Some(interval_secs) = parse_shorthand_interval_secs(value) {
        return Ok(ScheduleCadence::Interval { interval_secs });
    }
    ParsedCron::parse(value)
        .map(|_| ScheduleCadence::Cron {
            expression: value.to_owned(),
        })
        .map_err(|_| ModularChoicesError::InvalidInput("invalid_cadence"))
}

/// Validate a loop cadence string: either a 5-field UTC cron expression parsed by
/// [`ParsedCron::parse`] or a bounded shorthand interval (`<n><s|m|h|d>` within
/// `MIN_INTERVAL_SECS..=MAX_INTERVAL_SECS`).
#[must_use]
pub fn validate_cadence(value: &str) -> bool {
    parse_loop_cadence(value).is_ok()
}

fn parse_shorthand_interval_secs(value: &str) -> Option<u64> {
    let bytes = value.as_bytes();
    if bytes.len() < 2 {
        return None;
    }
    let unit = bytes[bytes.len() - 1];
    let multiplier = match unit {
        b's' => 1u64,
        b'm' => SECONDS_PER_MINUTE,
        b'h' => SECONDS_PER_HOUR,
        b'd' => SECONDS_PER_DAY,
        _ => return None,
    };
    let num_str = &value[..value.len() - 1];
    if !num_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let count = num_str.parse::<u64>().ok()?;
    let total_secs = count.checked_mul(multiplier)?;
    (MIN_INTERVAL_SECS..=MAX_INTERVAL_SECS)
        .contains(&total_secs)
        .then_some(total_secs)
}

/// Validate a loop provider override (`[a-z0-9_-]{1,32}`, non-secret).
#[must_use]
pub fn validate_loop_provider(value: &str) -> bool {
    validate_provider_key(value) && !looks_like_raw_secret(value, true)
}

fn deserialize_double_option<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Some(Option::<T>::deserialize(deserializer)?))
}

/// Persisted per-loop override entry in `<state_dir>/loops-config.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoopOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compute: Option<fw_core::policy_eval::compute::ComputeContext>,
    #[serde(default, skip_serializing_if = "crate::schedules::ActionsMode::is_off")]
    pub actions_mode: crate::schedules::ActionsMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cadence: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<LoopCategory>,
    #[serde(default)]
    pub updated_at_ms: i64,
}

/// Persisted loop overrides stored in `<state_dir>/loops-config.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoopsConfig {
    pub schema_version: u8,
    #[serde(default)]
    pub overrides: BTreeMap<String, LoopOverride>,
    #[serde(default)]
    pub updated_at_ms: i64,
}

impl Default for LoopsConfig {
    fn default() -> Self {
        Self {
            schema_version: MODULAR_CHOICES_SCHEMA_VERSION,
            overrides: BTreeMap::new(),
            updated_at_ms: 0,
        }
    }
}

impl LoopsConfig {
    /// Validate schema version, loop IDs, and persisted cadence/provider overrides.
    pub fn validate(&self) -> Result<(), ModularChoicesError> {
        if self.schema_version != MODULAR_CHOICES_SCHEMA_VERSION {
            return Err(ModularChoicesError::InvalidInput("invalid_schema_version"));
        }
        for (id, entry) in &self.overrides {
            validate_loop_text(entry.name.as_deref(), entry.prompt.as_deref())?;
            if find_catalog_loop(id).is_none() {
                return Err(ModularChoicesError::InvalidInput("unknown_loop_id"));
            }
            if let Some(cadence) = entry.cadence.as_deref()
                && !validate_cadence(cadence)
            {
                return Err(ModularChoicesError::InvalidInput("invalid_cadence"));
            }
            if let Some(provider) = entry.provider.as_deref()
                && !validate_loop_provider(provider)
            {
                return Err(ModularChoicesError::InvalidInput("invalid_provider"));
            }
        }
        Ok(())
    }
}

/// Resolved view of a single catalog loop with persisted overrides merged in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LoopCatalogEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compute: Option<fw_core::policy_eval::compute::ComputeContext>,
    #[serde(default, skip_serializing_if = "crate::schedules::ActionsMode::is_off")]
    pub actions_mode: crate::schedules::ActionsMode,
    pub id: String,
    pub category: LoopCategory,
    pub name: String,
    pub description: String,
    pub enabled: bool,
    pub default_enabled: bool,
    /// `true` only when the user explicitly opted this loop in via `loops-config.json`
    /// (`enabled: true`). Only opted-in loops are dispatched by the native scheduler.
    pub opted_in: bool,
    /// `true` only when this loop will really be dispatched: enabled, opted in and
    /// the daemon scheduler executes work. `enabled` alone is a stored preference.
    pub effective_active: bool,
    /// Why `effective_active` is `false` (`disabled`, `not_opted_in` or the
    /// scheduler mode such as `record_only`); `None` when active.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inactive_reason: Option<String>,
    pub cadence: String,
    pub default_cadence: String,
    pub provider: String,
    pub default_provider: String,
    pub prompt: String,
    pub default_prompt: &'static str,
    pub default_name: &'static str,
    pub default_category: LoopCategory,
    pub has_override: bool,
    pub updated_at_ms: i64,
}

/// Grouped catalog view split into `improvement` and `autopilot` loops.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LoopCatalogGroups {
    pub improvement: Vec<LoopCatalogEntry>,
    pub autopilot: Vec<LoopCatalogEntry>,
}

/// Full resolved loop catalog response payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResolvedLoopCatalog {
    pub groups: LoopCatalogGroups,
    pub loops: Vec<LoopCatalogEntry>,
    pub updated_at_ms: i64,
}

impl LoopCatalogEntry {
    /// Downgrade `effective_active` when the scheduler cannot launch work.
    fn apply_scheduler(&mut self, scheduler: &crate::schedules::SchedulerStatus) {
        if self.effective_active && !scheduler.executes {
            self.effective_active = false;
            self.inactive_reason = Some(format!("scheduler_{}", scheduler.mode.as_str()));
        }
    }
}

pub use crate::rag_config::ModularChoicesError;

include!("modular_choices/resolution.rs");
