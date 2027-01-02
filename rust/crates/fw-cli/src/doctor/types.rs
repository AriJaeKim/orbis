use std::path::PathBuf;

use chrono::{DateTime, FixedOffset};
use serde_json::{Value, json};

use crate::providers::AuthMode;
use crate::redact;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckState {
    Ok,
    Warn,
    Blocked,
    Unknown,
}

impl CheckState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::Blocked => "blocked",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapabilityState {
    Ready,
    Blocked,
    Unknown,
}

impl CapabilityState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Blocked => "blocked",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityVerdict {
    pub state: CapabilityState,
    pub reason: String,
}

impl CapabilityVerdict {
    pub(super) fn ready(reason: impl Into<String>) -> Self {
        Self {
            state: CapabilityState::Ready,
            reason: reason.into(),
        }
    }

    pub(super) fn blocked(reason: impl Into<String>) -> Self {
        Self {
            state: CapabilityState::Blocked,
            reason: reason.into(),
        }
    }

    pub(super) fn unknown(reason: impl Into<String>) -> Self {
        Self {
            state: CapabilityState::Unknown,
            reason: reason.into(),
        }
    }

    pub(super) fn to_json(&self) -> Value {
        json!({
            "state": self.state.as_str(),
            "reason": redact::scrub(&self.reason, None),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capabilities {
    pub saved_status: CapabilityVerdict,
    pub native_mcp: CapabilityVerdict,
}

#[derive(Debug, Clone)]
pub struct Check {
    pub component: &'static str,
    pub state: CheckState,
    pub reason: String,
    pub fix: Option<&'static str>,
    pub details: Value,
}

impl Check {
    pub(super) fn new(component: &'static str, state: CheckState, reason: impl Into<String>) -> Self {
        Self {
            component,
            state,
            reason: reason.into(),
            fix: None,
            details: Value::Null,
        }
    }

    pub(super) fn fix(mut self, instruction: &'static str) -> Self {
        self.fix = Some(instruction);
        self
    }

    pub(super) fn details(mut self, details: Value) -> Self {
        self.details = details;
        self
    }

    pub fn blocking(&self) -> bool {
        self.state == CheckState::Blocked
    }

    pub(super) fn to_json(&self, observed_at: &str) -> Value {
        json!({
            "component": self.component,
            "state": self.state.as_str(),
            "reason": self.reason,
            "blocking": self.blocking(),
            "observed_at": observed_at,
            "fix": self.fix.map(|instruction| json!({
                "command": Value::Null,
                "instruction": instruction,
                "changes": "none",
                "requires_confirmation": false,
            })),
            "details": self.details,
        })
    }
}

/// Inputs for one doctor run. Everything that touches the host is explicit so tests are hermetic.
#[derive(Debug, Clone)]
pub struct DoctorInputs {
    pub skill_dir: PathBuf,
    /// Explicit config path; `None` uses `<skill-dir>/config.json` where absence is allowed.
    pub config_path: Option<PathBuf>,
    /// Explicit binary search directories; empty uses the default search order.
    pub bin_dirs: Vec<PathBuf>,
    pub max_snapshot_age_s: f64,
    pub now: DateTime<FixedOffset>,
    /// `--plan` selection; `None` keeps the base reader only (no implicit opt-ins).
    pub selected: Option<Vec<String>>,
}

pub struct DoctorOutcome {
    pub exit_code: i32,
    pub json_output: Value,
    pub text_output: String,
}

impl DoctorOutcome {
    pub(crate) fn with_mode(mut self, mode: fw_hooks::doctor::ReportMode) -> Self {
        use fw_hooks::doctor::ReportMode;
        if mode == ReportMode::Full {
            return self;
        }
        let doc = &mut self.json_output;
        let counts = &doc["summary"];
        self.text_output = format!(
            "doctor: {} ({} pass, {} warn, {} fail, {} unknown)",
            doc["outcome"].as_str().unwrap_or_default(),
            counts["pass"],
            counts["warn"],
            counts["fail"],
            counts["unknown"]
        );
        if mode == ReportMode::Summary {
            doc.as_object_mut().unwrap().retain(|key, _| {
                matches!(
                    key.as_str(),
                    "schema" | "schema_version" | "ok" | "outcome" | "checked_at" | "summary"
                )
            });
        } else {
            for check in doc["checks"].as_array_mut().unwrap() {
                check.as_object_mut().unwrap().retain(|key, _| {
                    matches!(key.as_str(), "component" | "state" | "reason" | "blocking")
                });
                if check["state"] != "ok" {
                    self.text_output.push_str(&format!(
                        "\n{}: {}",
                        check["component"].as_str().unwrap_or_default(),
                        check["reason"].as_str().unwrap_or_default()
                    ));
                }
            }
        }
        self
    }
}

/// Facts gathered by the read-only checks, reused by the planner and capability verdicts.
#[derive(Debug, Default)]
pub(super) struct Facts {
    pub(super) skill_dir_error: Option<&'static str>,
    pub(super) config_state: ConfigState,
    pub(super) providers: Vec<ProviderFact>,
    pub(super) snapshot_ready: bool,
    pub(super) saved_status: Option<CapabilityVerdict>,
    pub(super) binaries: Vec<(&'static str, bool)>,
    pub(super) hooks_engine_rust: bool,
    pub(super) mcp_engine_rust: bool,
    pub(super) mcp_registration: McpRegistration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum McpRegistration {
    Rust,
    NonRust,
    Unknown(&'static str),
}

impl Default for McpRegistration {
    fn default() -> Self {
        Self::Unknown("install_record_missing")
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum ConfigState {
    #[default]
    Valid,
    MissingDefaults,
    Invalid,
}

#[derive(Debug, Clone)]
pub(super) struct ProviderFact {
    pub(super) id: String,
    pub(super) enabled: bool,
    pub(super) auth_mode: AuthMode,
    pub(super) protocol: &'static str,
    pub(super) api_key_env: Option<String>,
    pub(super) auth: &'static str,
}
