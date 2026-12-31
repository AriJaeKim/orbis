//! Versioned delegation contract between an orchestrator and its workers.
//!
//! The orchestrator sends a [`TaskPacket`] and the worker answers with a
//! [`ResultReceipt`]. The execution role is decided by the server, never by a
//! model or seat name, and delegation is limited to one level: an orchestrator
//! may start workers, but a worker may not start workers of its own.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Current version of the packet and receipt formats.
pub const DELEGATION_CONTRACT_VERSION: u16 = 1;
/// Deepest delegation allowed: the orchestrator's direct workers sit at depth 1.
pub const MAX_DELEGATION_DEPTH: u8 = 1;
/// Depth of the orchestrator itself.
pub const ORCHESTRATOR_DEPTH: u8 = 0;

pub const MAX_TASK_ID_BYTES: usize = 128;
/// Seat ids follow the daemon id rule: 1-64 bytes.
pub const MAX_SEAT_ID_BYTES: usize = 64;
pub const MAX_OBJECTIVE_BYTES: usize = 16 * 1024;
pub const MAX_SUMMARY_BYTES: usize = 16 * 1024;
pub const MAX_LIST_ITEMS: usize = 32;
pub const MAX_LIST_ITEM_BYTES: usize = 512;
pub const MIN_BASE_SHA_LEN: usize = 7;
pub const MAX_BASE_SHA_LEN: usize = 64;
pub const DEFAULT_TIMEOUT_SECONDS: u32 = 30 * 60;
pub const MAX_TIMEOUT_SECONDS: u32 = 24 * 60 * 60;
pub const DEFAULT_MAX_ATTEMPTS: u8 = 1;
pub const MAX_ATTEMPTS: u8 = 5;

/// Who a run acts as. Only the server assigns `Orchestrator`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionRole {
    Orchestrator,
    #[default]
    Worker,
}

impl ExecutionRole {
    pub fn is_orchestrator(self) -> bool {
        self == Self::Orchestrator
    }

    /// Orchestrators are exempt from worker pacing; workers never are.
    pub fn exempt_from_worker_pacing(self) -> bool {
        self.is_orchestrator()
    }

    pub fn is_worker(self) -> bool {
        self == Self::Worker
    }
}

/// What a run may do. A missing field is denied; a missing grant is
/// [`CapabilityGrant::WORKER_DEFAULT`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CapabilityGrant {
    #[serde(default)]
    pub read: bool,
    #[serde(default)]
    pub edit: bool,
    #[serde(default)]
    pub test: bool,
    #[serde(default)]
    pub delegate: bool,
    #[serde(default)]
    pub publish: bool,
    #[serde(default)]
    pub merge: bool,
}

impl CapabilityGrant {
    pub const NONE: Self = Self {
        read: false,
        edit: false,
        test: false,
        delegate: false,
        publish: false,
        merge: false,
    };
    /// Default worker grant: read, edit and test, nothing that leaves the run.
    pub const WORKER_DEFAULT: Self = Self {
        read: true,
        edit: true,
        test: true,
        ..Self::NONE
    };
    pub const ORCHESTRATOR: Self = Self {
        read: true,
        edit: true,
        test: true,
        delegate: true,
        publish: true,
        merge: true,
    };
}

impl Default for CapabilityGrant {
    fn default() -> Self {
        Self::WORKER_DEFAULT
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    #[default]
    Implement,
    Review,
    Research,
    Test,
    Fix,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskIsolation {
    None,
    #[default]
    Worktree,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskScope {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_sha: Option<String>,
    /// Repository-relative paths the worker may change. Empty means read-only.
    #[serde(default)]
    pub write_paths: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskConstraints {
    #[serde(default)]
    pub isolation: TaskIsolation,
    #[serde(default)]
    pub capabilities: CapabilityGrant,
    /// Whether the worker may delegate. Always false at the depth limit.
    #[serde(default)]
    pub delegate: bool,
    /// Whether the worker may push or open a pull request. Always false.
    #[serde(default)]
    pub publish: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct TaskBudget {
    pub timeout_seconds: u32,
    pub max_attempts: u8,
}

impl Default for TaskBudget {
    fn default() -> Self {
        Self {
            timeout_seconds: DEFAULT_TIMEOUT_SECONDS,
            max_attempts: DEFAULT_MAX_ATTEMPTS,
        }
    }
}

/// Work handed from an orchestrator to one worker.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskPacket {
    pub version: u16,
    pub task_id: String,
    pub objective: String,
    #[serde(default)]
    pub task_kind: TaskKind,
    #[serde(default)]
    pub worker_role: ExecutionRole,
    #[serde(default)]
    pub scope: TaskScope,
    #[serde(default)]
    pub constraints: TaskConstraints,
    #[serde(default)]
    pub acceptance: Vec<String>,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    #[serde(default)]
    pub budget: TaskBudget,
}

impl TaskPacket {
    /// True when the worker may change nothing: no `edit` capability or no
    /// `scope.write_paths`. The host runs such a worker in read-only mode.
    pub fn is_read_only(&self) -> bool {
        !self.constraints.capabilities.edit || self.scope.write_paths.is_empty()
    }

    /// True when the packet requires a daemon-provisioned worktree.
    pub fn requires_worktree(&self) -> bool {
        self.constraints.isolation == TaskIsolation::Worktree
    }
}

/// A run's grant must equal the capabilities of the packet it carries, if any.
pub fn check_grant_matches_packet(
    grant: &CapabilityGrant,
    packet: Option<&TaskPacket>,
) -> Result<(), DelegationError> {
    match packet {
        Some(packet) if packet.constraints.capabilities != *grant => Err(invalid(
            "capability_grant",
            "must equal task_packet.constraints.capabilities",
        )),
        _ => Ok(()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptStatus {
    Completed,
    Partial,
    Blocked,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Passed,
    Failed,
    Skipped,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReceiptCheck {
    pub name: String,
    pub status: CheckStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// A worker's answer to a [`TaskPacket`]. The host fills the last four fields.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResultReceipt {
    pub version: u16,
    pub task_id: String,
    pub attempt: u8,
    pub status: ReceiptStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    #[serde(default)]
    pub changed_paths: Vec<String>,
    #[serde(default)]
    pub checks: Vec<ReceiptCheck>,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    /// Claims the worker could not verify.
    #[serde(default)]
    pub unverified: Vec<String>,
    #[serde(default)]
    pub blockers: Vec<String>,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DelegationError {
    UnsupportedVersion(u16),
    InvalidField { field: &'static str, reason: String },
    DepthExceeded { depth: u8 },
    RoleNotAllowed(ExecutionRole),
    CapabilityNotAllowed(&'static str),
    ReceiptMismatch(String),
}

impl DelegationError {
    /// Stable machine-readable code for API responses.
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnsupportedVersion(_) => "unsupported_contract_version",
            Self::InvalidField { .. } => "invalid_task_packet",
            Self::DepthExceeded { .. } => "delegation_depth_exceeded",
            Self::RoleNotAllowed(_) => "execution_role_not_allowed",
            Self::CapabilityNotAllowed(_) => "capability_not_allowed",
            Self::ReceiptMismatch(_) => "invalid_result_receipt",
        }
    }

    /// True when the caller is asking for authority it does not have.
    pub fn is_forbidden(&self) -> bool {
        matches!(
            self,
            Self::DepthExceeded { .. } | Self::RoleNotAllowed(_) | Self::CapabilityNotAllowed(_)
        )
    }
}

impl std::fmt::Display for DelegationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedVersion(v) => write!(
                f,
                "contract version {v} is not supported (expected {DELEGATION_CONTRACT_VERSION})"
            ),
            Self::InvalidField { field, reason } => write!(f, "{field}: {reason}"),
            Self::DepthExceeded { depth } => write!(
                f,
                "a run at delegation depth {depth} may not delegate (max depth {MAX_DELEGATION_DEPTH}); \
                 return a blocker to the parent instead"
            ),
            Self::RoleNotAllowed(role) => {
                write!(f, "a delegated run may not claim the {role:?} role")
            }
            Self::CapabilityNotAllowed(cap) => {
                write!(f, "workers may not be granted the {cap} capability")
            }
            Self::ReceiptMismatch(reason) => write!(f, "result receipt: {reason}"),
        }
    }
}

impl std::error::Error for DelegationError {}

fn invalid(field: &'static str, reason: impl Into<String>) -> DelegationError {
    DelegationError::InvalidField {
        field,
        reason: reason.into(),
    }
}

fn check_version(version: u16) -> Result<(), DelegationError> {
    if version == DELEGATION_CONTRACT_VERSION {
        Ok(())
    } else {
        Err(DelegationError::UnsupportedVersion(version))
    }
}

/// Task ids are short and use only letters, digits and `-_.:`.
pub fn validate_task_id(task_id: &str) -> Result<(), DelegationError> {
    let ok_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':');
    if task_id.is_empty() || task_id.len() > MAX_TASK_ID_BYTES || !task_id.chars().all(ok_char) {
        return Err(invalid(
            "task_id",
            format!("must be 1-{MAX_TASK_ID_BYTES} characters of [A-Za-z0-9-_.:]"),
        ));
    }
    Ok(())
}

fn check_text(field: &'static str, text: &str, max: usize, required: bool) -> Result<(), DelegationError> {
    if required && text.trim().is_empty() {
        return Err(invalid(field, "must not be empty"));
    }
    if text.len() > max {
        return Err(invalid(field, format!("must be at most {max} bytes")));
    }
    Ok(())
}

fn check_list(field: &'static str, items: &[String]) -> Result<(), DelegationError> {
    if items.len() > MAX_LIST_ITEMS {
        return Err(invalid(field, format!("must have at most {MAX_LIST_ITEMS} items")));
    }
    for item in items {
        check_text(field, item, MAX_LIST_ITEM_BYTES, true)?;
    }
    Ok(())
}

fn check_sha(field: &'static str, sha: &str) -> Result<(), DelegationError> {
    let len_ok = (MIN_BASE_SHA_LEN..=MAX_BASE_SHA_LEN).contains(&sha.len());
    if !len_ok || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(invalid(
            field,
            format!("must be {MIN_BASE_SHA_LEN}-{MAX_BASE_SHA_LEN} hex characters"),
        ));
    }
    Ok(())
}

/// A write path is repository-relative and never climbs out of the repository.
fn check_relative_path(field: &'static str, path: &str) -> Result<(), DelegationError> {
    let normalized = path.replace('\\', "/");
    let absolute = normalized.starts_with('/') || normalized.as_bytes().get(1) == Some(&b':');
    if absolute || normalized.split('/').any(|part| part == "..") {
        return Err(invalid(field, format!("{path:?} must be a relative path inside the repository")));
    }
    Ok(())
}

/// Depth a new child run gets, or an error when the parent may not delegate.
pub fn enforce_delegation_depth(parent_depth: u8) -> Result<u8, DelegationError> {
    if parent_depth >= MAX_DELEGATION_DEPTH {
        return Err(DelegationError::DepthExceeded {
            depth: parent_depth,
        });
    }
    Ok(parent_depth + 1)
}

/// A delegated run is always a worker, and workers may not delegate, publish or merge.
pub fn enforce_worker_capabilities(
    role: ExecutionRole,
    grant: &CapabilityGrant,
) -> Result<(), DelegationError> {
    if role.is_orchestrator() {
        return Err(DelegationError::RoleNotAllowed(role));
    }
    for (allowed, name) in [
        (grant.merge, "merge"),
        (grant.publish, "publish"),
        (grant.delegate, "delegate"),
    ] {
        if allowed {
            return Err(DelegationError::CapabilityNotAllowed(name));
        }
    }
    Ok(())
}

pub fn validate_task_packet(packet: &TaskPacket) -> Result<(), DelegationError> {
    check_version(packet.version)?;
    validate_task_id(&packet.task_id)?;
    check_text("objective", &packet.objective, MAX_OBJECTIVE_BYTES, true)?;
    enforce_worker_capabilities(packet.worker_role, &packet.constraints.capabilities)?;
    if packet.constraints.delegate {
        return Err(DelegationError::CapabilityNotAllowed("delegate"));
    }
    if packet.constraints.publish {
        return Err(DelegationError::CapabilityNotAllowed("publish"));
    }
    if let Some(project) = &packet.scope.project {
        check_text("scope.project", project, MAX_LIST_ITEM_BYTES, true)?;
    }
    if let Some(sha) = &packet.scope.base_sha {
        check_sha("scope.base_sha", sha)?;
    }
    check_list("scope.write_paths", &packet.scope.write_paths)?;
    for path in &packet.scope.write_paths {
        check_relative_path("scope.write_paths", path)?;
    }
    if !packet.scope.write_paths.is_empty() && !packet.constraints.capabilities.edit {
        return Err(invalid("scope.write_paths", "require the edit capability"));
    }
    check_list("acceptance", &packet.acceptance)?;
    check_list("evidence_refs", &packet.evidence_refs)?;
    let budget = packet.budget;
    if budget.timeout_seconds == 0 || budget.timeout_seconds > MAX_TIMEOUT_SECONDS {
        return Err(invalid(
            "budget.timeout_seconds",
            format!("must be 1-{MAX_TIMEOUT_SECONDS}"),
        ));
    }
    if budget.max_attempts == 0 || budget.max_attempts > MAX_ATTEMPTS {
        return Err(invalid("budget.max_attempts", format!("must be 1-{MAX_ATTEMPTS}")));
    }
    Ok(())
}

fn path_within(path: &str, scope: &str) -> bool {
    let path = path.replace('\\', "/");
    let scope = scope.replace('\\', "/");
    let scope = scope.trim_end_matches('/');
    path == scope || path.starts_with(&format!("{scope}/"))
}

/// Checks a receipt on its own and, when given, against the packet it answers.
pub fn validate_result_receipt(
    receipt: &ResultReceipt,
    packet: Option<&TaskPacket>,
) -> Result<(), DelegationError> {
    check_version(receipt.version)?;
    validate_task_id(&receipt.task_id)?;
    if receipt.attempt == 0 || receipt.attempt > MAX_ATTEMPTS {
        return Err(invalid("attempt", format!("must be 1-{MAX_ATTEMPTS}")));
    }
    if let Some(sha) = &receipt.head_sha {
        check_sha("head_sha", sha)?;
    }
    check_text("summary", &receipt.summary, MAX_SUMMARY_BYTES, false)?;
    for (field, list) in [
        ("changed_paths", &receipt.changed_paths),
        ("evidence_refs", &receipt.evidence_refs),
        ("unverified", &receipt.unverified),
        ("blockers", &receipt.blockers),
    ] {
        check_list(field, list)?;
    }
    for path in &receipt.changed_paths {
        check_relative_path("changed_paths", path)?;
    }
    if receipt.checks.len() > MAX_LIST_ITEMS {
        return Err(invalid("checks", format!("must have at most {MAX_LIST_ITEMS} items")));
    }
    for check in &receipt.checks {
        check_text("checks.name", &check.name, MAX_LIST_ITEM_BYTES, true)?;
        if let Some(detail) = &check.detail {
            check_text("checks.detail", detail, MAX_LIST_ITEM_BYTES, false)?;
        }
    }
    if receipt.status == ReceiptStatus::Blocked && receipt.blockers.is_empty() {
        return Err(invalid("blockers", "a blocked receipt must name at least one blocker"));
    }
    let Some(packet) = packet else {
        return Ok(());
    };
    if receipt.task_id != packet.task_id {
        return Err(DelegationError::ReceiptMismatch(format!(
            "task_id {:?} does not match packet {:?}",
            receipt.task_id, packet.task_id
        )));
    }
    if receipt.attempt > packet.budget.max_attempts {
        return Err(DelegationError::ReceiptMismatch(format!(
            "attempt {} exceeds the packet budget of {}",
            receipt.attempt, packet.budget.max_attempts
        )));
    }
    if let Some(outside) = receipt
        .changed_paths
        .iter()
        .find(|p| !packet.scope.write_paths.iter().any(|scope| path_within(p, scope)))
    {
        return Err(DelegationError::ReceiptMismatch(format!(
            "changed path {outside:?} is outside the packet write_paths"
        )));
    }
    Ok(())
}

#[cfg(test)]
#[path = "delegation_contract_tests.rs"]
mod tests;
