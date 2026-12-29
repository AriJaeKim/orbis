//! New-computer onboarding: discovery, reviewed plan, apply and dry-run verification.
//!
//! Every shape is versioned separately from the legacy peer report. Responses name
//! configured roots and never carry private paths, credentials or raw remotes.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const ONBOARDING_SCHEMA_VERSION: u8 = 1;
pub const ONBOARDING_DISCOVER: &str = "/v1/onboarding/discover";
pub const ONBOARDING_PLAN: &str = "/v1/onboarding/plan";
pub const ONBOARDING_APPLY: &str = "/v1/onboarding/apply";
pub const ONBOARDING_VERIFY: &str = "/v1/onboarding/verify";

/// What this computer does in the fleet. A new computer starts as `local_only`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OnboardingRole {
    #[default]
    LocalOnly,
    /// Link and sync settings without running or sending work.
    PeerOnly,
    SendOnly,
    ReceiveReadOnly,
    SendAndReceive,
}

impl OnboardingRole {
    #[must_use]
    pub const fn sends(self) -> bool {
        matches!(self, Self::SendOnly | Self::SendAndReceive)
    }

    #[must_use]
    pub const fn receives(self) -> bool {
        matches!(self, Self::ReceiveReadOnly | Self::SendAndReceive)
    }
}

/// Exact model IDs allowed for one provider instance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OnboardingRunner {
    pub provider: String,
    pub instance: String,
    pub models: Vec<String>,
}

/// One local checkout to register and optionally share.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OnboardingProject {
    /// Name of a configured workspace root, never a path.
    pub root: String,
    /// Canonical identity, for example `github.com/owner/repo`.
    pub repo: String,
    pub preferred_id: String,
    pub name: String,
}

/// Permission for linked computers to run work here. Everything defaults to denied.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OnboardingIncoming {
    pub allow: bool,
    #[serde(default)]
    pub senders: Vec<String>,
    #[serde(default)]
    pub providers: Vec<String>,
    #[serde(default)]
    pub roots: Vec<String>,
    /// Allow project-free portable jobs from these senders.
    #[serde(default)]
    pub portable: bool,
    /// Allow schedules handed over by these senders.
    #[serde(default)]
    pub schedules: bool,
}

/// The reviewed file passed to `plan` and `apply`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OnboardingDesired {
    pub schema_version: u8,
    pub role: OnboardingRole,
    #[serde(default)]
    pub runners: Vec<OnboardingRunner>,
    #[serde(default)]
    pub projects: Vec<OnboardingProject>,
    #[serde(default)]
    pub incoming: OnboardingIncoming,
}

/// State of this computer's private onboarding policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OnboardingState {
    /// No policy was ever applied. Existing sharing settings stay in effect.
    Unconfigured,
    Active,
    /// An apply is unfinished. Nothing is shared until it completes.
    Denied,
    /// The policy cannot be read. Nothing is shared until it is reviewed again.
    Corrupt,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OnboardingRoot {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub linked_worktree: bool,
    pub reasons: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OnboardingProjectCandidate {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_tag: Option<String>,
    pub archived: bool,
    pub shared: bool,
}

/// Unknown capability values stay `null`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OnboardingModel {
    pub id: String,
    pub label: String,
    pub retired: bool,
    pub context_window_tokens: Option<u64>,
    pub max_output_tokens: Option<u64>,
    pub supports_tools: Option<bool>,
    pub supports_vision: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OnboardingProvider {
    /// Runner key used by desired state and `provider:` capabilities.
    pub provider: String,
    pub catalog_id: String,
    pub instance: String,
    pub installed: Option<bool>,
    pub authenticated: Option<bool>,
    pub policy_allowed: bool,
    pub transport_ready: bool,
    /// Usage and admission currently permit a launch.
    pub admitted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_fetched_at: Option<String>,
    pub models: Vec<OnboardingModel>,
    pub local_eligible: bool,
    pub remote_eligible: bool,
    pub reasons: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OnboardingRunnerKind {
    Builtin,
    CustomHarness,
    LocalLlm,
}

/// A runner on this computer. Only built-in runners can serve linked computers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OnboardingRunnerCandidate {
    pub id: String,
    pub name: String,
    pub kind: OnboardingRunnerKind,
    pub enabled: Option<bool>,
    pub installed: Option<bool>,
    pub remote_eligible: bool,
    pub reasons: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OnboardingIdentity {
    pub node_id: String,
    pub pinned: bool,
    pub services_allowed: bool,
    pub schedules_allowed: bool,
    pub eligible: bool,
    pub reasons: Vec<String>,
}

/// `GET /v1/onboarding/discover`. Read-only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OnboardingDiscovery {
    pub schema_version: u8,
    pub host: String,
    pub revision: String,
    pub state: OnboardingState,
    pub role: Option<OnboardingRole>,
    pub incoming: Option<OnboardingIncoming>,
    pub roots: Vec<OnboardingRoot>,
    pub projects: Vec<OnboardingProjectCandidate>,
    pub providers: Vec<OnboardingProvider>,
    pub runners: Vec<OnboardingRunnerCandidate>,
    pub identities: Vec<OnboardingIdentity>,
    pub reasons: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OnboardingProjectAction {
    Create,
    Reuse,
    /// Reuse a registered project and record its repository identity.
    Tag,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OnboardingResolvedProject {
    pub root: String,
    pub repo: String,
    pub id: String,
    pub action: OnboardingProjectAction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OnboardingChangeAction {
    Set,
    Add,
    Remove,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OnboardingChange {
    /// `role`, `runner`, `project`, `capability`, `shared_project`, `incoming`, `sender`.
    pub section: String,
    pub action: OnboardingChangeAction,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OnboardingNotice {
    pub code: String,
    /// The provider, root, model or computer it concerns. Never a path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
}

/// `POST /v1/onboarding/plan`. Applying `plan_hash` accepts every confirmation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OnboardingPlan {
    pub schema_version: u8,
    pub host: String,
    pub revision: String,
    pub plan_hash: String,
    pub unchanged: bool,
    pub desired: OnboardingDesired,
    pub projects: Vec<OnboardingResolvedProject>,
    pub changes: Vec<OnboardingChange>,
    /// Linked computers that gain or keep permission to run work here.
    pub audience: Vec<String>,
    pub confirmations: Vec<OnboardingNotice>,
    pub blockers: Vec<OnboardingNotice>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OnboardingApply {
    pub desired: OnboardingDesired,
    pub plan_hash: String,
    pub client_request_id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OnboardingApplyStatus {
    Applied,
    Unchanged,
}

/// `POST /v1/onboarding/apply`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OnboardingReceipt {
    pub schema_version: u8,
    pub host: String,
    pub status: OnboardingApplyStatus,
    pub plan_hash: String,
    /// Policy revision written by this apply.
    pub policy_revision: u64,
    pub role: OnboardingRole,
    pub state: OnboardingState,
    pub projects: Vec<OnboardingResolvedProject>,
    /// Differences between the committed policy and this computer now.
    pub drift: Vec<OnboardingNotice>,
    /// Incoming work still needs a dry-run check from the sender.
    pub sender_verification_pending: bool,
}

/// `POST /v1/onboarding/verify`. Only `dry_run: true` is accepted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OnboardingVerifyRequest {
    pub dry_run: bool,
    pub target_node: String,
    pub repo: String,
    pub parent_thread_id: String,
    pub provider: String,
    pub model: String,
    /// Only `research`.
    pub task_kind: String,
    /// Only `read_only`.
    pub permission_mode: String,
}

/// A refusal has `eligible: false`, a `stage` and at least one blocker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OnboardingVerifyResponse {
    pub schema_version: u8,
    pub eligible: bool,
    pub target_node: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_project_id: Option<String>,
    pub provider: String,
    pub model: String,
    pub receiver_checked: bool,
    pub launched: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    pub blockers: Vec<String>,
    pub checked_at: i64,
    pub version: String,
}

/// Body of `POST /v1/peers?scope=handoff_preflight` replies.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HandoffPreflight {
    pub schema_version: u8,
    pub eligible: bool,
    pub launched: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    pub blockers: Vec<String>,
}

/// A runner a linked computer offers now. It is not a running worker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PeerRunner {
    pub provider: String,
    pub models: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PeerRun {
    pub id: String,
    pub parent_thread_id: String,
    pub provider: String,
    pub model: String,
    pub state: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PeerSharedProject {
    pub id: String,
    pub name: String,
    pub repo_tag: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PeerCapacity {
    pub ram_pct: Option<f64>,
    pub cpu_pct: Option<f64>,
    pub active_heavy_jobs: Option<usize>,
    pub capabilities: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PeerReadiness {
    pub node_id: String,
    /// `online`, `offline` or `login_required`.
    pub status: String,
    /// The computer returns results for submitted work.
    pub results: bool,
    /// Fresh capacity, or `null` when unknown.
    pub capacity: Option<PeerCapacity>,
    pub models: std::collections::BTreeMap<String, Vec<String>>,
    pub projects: Vec<PeerSharedProject>,
    /// Available runners. Never use these IDs to look up a delegate result.
    pub agents: Vec<PeerRunner>,
    /// Recent workers started from this computer.
    pub runs: Vec<PeerRun>,
}

/// `GET /v1/peers?view=readiness`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PeerReadinessView {
    pub schema_version: u8,
    pub peers: Vec<PeerReadiness>,
}
