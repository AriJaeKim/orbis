//! This computer's private onboarding policy and its recovery journal.
//!
//! One owner-only file outside synced settings holds both, so a crash can never leave an
//! active grant beside an unfinished apply. An unfinished, damaged, removed or foreign file
//! denies peer work. A computer that was never onboarded keeps its earlier behavior.

use super::repo;
use crate::{
    peer_identity::{VerifiedPeerRequest, trust::PeerTrustStore},
    storage,
};
use fw_contract::onboarding::{
    ONBOARDING_SCHEMA_VERSION, OnboardingIncoming, OnboardingReceipt, OnboardingRole,
    OnboardingRunner, OnboardingState,
};
use serde::{Deserialize, Serialize};
use std::{io, path::Path};

const DIR: &str = "onboarding";
const FILE: &str = "policy.json";
const MAX_POLICY_BYTES: usize = 1024 * 1024;
pub(in crate::http) const MAX_RECEIPTS: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PolicyProject {
    pub id: String,
    pub root: String,
    pub repo: String,
    /// The local origin configuration that was reviewed.
    pub identity: String,
}

/// A sender keeps its grant only while this same pin is in force.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PolicySender {
    pub node_id: String,
    pub pinned_at_secs: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Stage {
    Projects,
    Capabilities,
    SharedProjects,
    Revalidate,
    Activate,
}

impl Stage {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Projects => "projects",
            Self::Capabilities => "capabilities",
            Self::SharedProjects => "shared_projects",
            Self::Revalidate => "revalidate",
            Self::Activate => "activate",
        }
    }
}

/// An apply that has closed admission and not finished. `stage` is the next step.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Journal {
    pub key: String,
    pub body_hash: String,
    pub plan_hash: String,
    pub stage: Stage,
    pub projects: Vec<PolicyProject>,
    pub senders: Vec<PolicySender>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StoredReceipt {
    pub key: String,
    pub body_hash: String,
    pub receipt: OnboardingReceipt,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Policy {
    pub schema_version: u8,
    pub host: String,
    pub revision: u64,
    pub role: OnboardingRole,
    pub runners: Vec<OnboardingRunner>,
    pub projects: Vec<PolicyProject>,
    pub incoming: OnboardingIncoming,
    pub senders: Vec<PolicySender>,
    /// Provider tags and shared project IDs that onboarding added, and may remove again.
    pub managed_tags: Vec<String>,
    pub managed_shared: Vec<String>,
    pub receipts: Vec<StoredReceipt>,
    pub pending: Option<Journal>,
}

impl Policy {
    pub(super) fn new() -> Self {
        Self {
            schema_version: ONBOARDING_SCHEMA_VERSION,
            host: crate::host::name().into(),
            revision: 0,
            role: OnboardingRole::LocalOnly,
            runners: Vec::new(),
            projects: Vec::new(),
            incoming: OnboardingIncoming::default(),
            senders: Vec::new(),
            managed_tags: Vec::new(),
            managed_shared: Vec::new(),
            receipts: Vec::new(),
            pending: None,
        }
    }

    fn valid(&self) -> bool {
        self.schema_version == ONBOARDING_SCHEMA_VERSION
            && self.host == crate::host::name()
            && self.receipts.len() <= MAX_RECEIPTS
    }
}

/// The stored policy, or why it can't be used.
#[derive(Clone, Debug)]
pub(crate) enum Stored {
    Missing,
    Corrupt,
    Policy(Box<Policy>),
}

impl Stored {
    pub(crate) fn load(state_dir: &Path) -> Self {
        let dir = state_dir.join(DIR);
        match dir.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Self::Missing,
            _ => {}
        }
        // The folder exists only after an apply, so a missing file was removed.
        storage::verify_dir_no_reparse(&dir)
            .and_then(|()| storage::read(&dir.join(FILE), MAX_POLICY_BYTES))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Policy>(&bytes).ok())
            .filter(Policy::valid)
            .map_or(Self::Corrupt, |policy| Self::Policy(Box::new(policy)))
    }

    pub(crate) fn policy(&self) -> Option<&Policy> {
        match self {
            Self::Policy(policy) => Some(policy),
            _ => None,
        }
    }

    pub(crate) fn state(&self) -> OnboardingState {
        match self {
            Self::Missing => OnboardingState::Unconfigured,
            Self::Corrupt => OnboardingState::Corrupt,
            Self::Policy(policy) if policy.pending.is_some() => OnboardingState::Denied,
            Self::Policy(_) => OnboardingState::Active,
        }
    }
}

pub(super) fn save(state_dir: &Path, policy: &Policy) -> io::Result<()> {
    let bytes = serde_json::to_vec(policy).map_err(io::Error::other)?;
    if bytes.len() > MAX_POLICY_BYTES {
        return Err(io::Error::other("onboarding policy is too large"));
    }
    let dir = state_dir.join(DIR);
    storage::ensure_dir_no_reparse(&dir)?;
    storage::atomic_private(&dir.join(FILE), &bytes)
}

/// Whether this computer may send work to a peer. Unconfigured computers keep sending.
pub(crate) fn may_send(state_dir: &Path) -> bool {
    match Stored::load(state_dir) {
        Stored::Missing => true,
        Stored::Corrupt => false,
        Stored::Policy(policy) => policy.pending.is_none() && policy.role.sends(),
    }
}

/// What one inbound peer request may use.
#[derive(Debug)]
pub(crate) enum Access {
    /// Never onboarded: the earlier Services and shared-project checks decide alone.
    Legacy,
    Denied(&'static str),
    Granted(Box<Policy>),
}

impl Access {
    /// `names` are the linked computers at the request's source address. Under a policy the
    /// request must also be signed by that one computer, and its reviewed pin must still hold.
    pub(crate) fn check(
        state_dir: &Path,
        names: &[String],
        verified: Option<&VerifiedPeerRequest>,
    ) -> Self {
        let policy = match Stored::load(state_dir) {
            Stored::Missing => return Self::Legacy,
            Stored::Corrupt => return Self::Denied("onboarding_policy_unavailable"),
            Stored::Policy(policy) => policy,
        };
        if policy.pending.is_some() {
            return Self::Denied("onboarding_incomplete");
        }
        if !policy.incoming.allow || !policy.role.receives() {
            return Self::Denied("incoming_not_allowed");
        }
        let [name] = names else {
            return Self::Denied("verified_link_required");
        };
        if verified.is_none_or(|v| !v.sender_peer_id.eq_ignore_ascii_case(name)) {
            return Self::Denied("verified_link_required");
        }
        let Some(sender) = policy.senders.iter().find(|s| s.node_id.eq_ignore_ascii_case(name))
        else {
            return Self::Denied("sender_not_allowed");
        };
        if pinned_at(state_dir, name) != Some(sender.pinned_at_secs) {
            return Self::Denied("sender_identity_changed");
        }
        Self::Granted(policy)
    }

    pub(crate) fn denied(&self) -> Option<&'static str> {
        match self {
            Self::Denied(code) => Some(code),
            _ => None,
        }
    }

    pub(crate) fn provider(&self, provider: &str) -> bool {
        match self {
            Self::Legacy => true,
            Self::Denied(_) => false,
            Self::Granted(policy) => policy.incoming.providers.iter().any(|p| p == provider),
        }
    }

    pub(crate) fn model(&self, provider: &str, model: &str) -> bool {
        match self {
            Self::Legacy => true,
            Self::Denied(_) => false,
            Self::Granted(policy) => {
                self.provider(provider)
                    && policy
                        .runners
                        .iter()
                        .any(|r| r.provider == provider && r.models.iter().any(|m| m == model))
            }
        }
    }

    /// Whether the peer may send work without a project, or a schedule.
    pub(crate) fn job(&self, schedule: bool) -> Result<(), &'static str> {
        match self {
            Self::Legacy => Ok(()),
            Self::Denied(code) => Err(code),
            Self::Granted(policy) if schedule => {
                policy.incoming.schedules.then_some(()).ok_or("peer_schedules_not_allowed")
            }
            Self::Granted(policy) => {
                policy.incoming.portable.then_some(()).ok_or("peer_portable_not_allowed")
            }
        }
    }

    /// The reviewed repository for a project row, when its checkout is still the reviewed one.
    pub(crate) fn project(
        &self,
        row: &serde_json::Value,
        roots: Option<&crate::workspace_routes::WorkspaceRoots>,
    ) -> Result<Option<String>, &'static str> {
        let policy = match self {
            Self::Legacy => return Ok(None),
            Self::Denied(code) => return Err(code),
            Self::Granted(policy) => policy,
        };
        let project = policy
            .projects
            .iter()
            .find(|p| row["id"] == p.id.as_str() && policy.incoming.roots.contains(&p.root))
            .ok_or("peer_project_not_shared")?;
        project_current(project, row, roots)?;
        Ok(Some(project.repo.clone()))
    }
}

/// Fails when the row, its workspace or the checkout's origin changed after review.
pub(super) fn project_current(
    project: &PolicyProject,
    row: &serde_json::Value,
    roots: Option<&crate::workspace_routes::WorkspaceRoots>,
) -> Result<(), &'static str> {
    const CHANGED: &str = "project_identity_changed";
    if row["archived"] == true {
        return Err("project_archived");
    }
    let roots = roots.ok_or("root_unavailable")?;
    let path = roots.roots.get(&project.root).ok_or("root_unavailable")?;
    if root_name(row, roots) != Some(project.root.as_str()) {
        return Err(CHANGED);
    }
    match repo::inspect(path) {
        Some(identity) if identity.fingerprint == project.identity => Ok(()),
        _ => Err(CHANGED),
    }
}

/// The configured root a project row is registered to: by name, or by the same folder.
pub(super) fn root_name<'a>(
    row: &serde_json::Value,
    roots: &'a crate::workspace_routes::WorkspaceRoots,
) -> Option<&'a str> {
    let workspace = row["workspace"].as_str().filter(|w| !w.trim().is_empty())?;
    if let Some((name, _)) = roots.roots.get_key_value(workspace) {
        return Some(name);
    }
    let folder = Path::new(workspace);
    let folder = folder.is_absolute().then(|| folder.canonicalize().ok()).flatten()?;
    roots
        .roots
        .iter()
        .find(|(_, path)| path.canonicalize().is_ok_and(|path| path == folder))
        .map(|(name, _)| name.as_str())
}

/// When this peer was pinned. `None` without one active pin.
pub(super) fn pinned_at(state_dir: &Path, name: &str) -> Option<u64> {
    let trust = PeerTrustStore::snapshot(state_dir).ok()?;
    let mut matches = trust
        .peers
        .iter()
        .filter(|p| !p.revoked && !p.keys.is_empty() && p.peer_id.eq_ignore_ascii_case(name));
    let peer = matches.next()?;
    matches.next().is_none().then_some(peer.pinned_at_secs)
}
