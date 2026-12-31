use super::*;

/// Observed host resource metrics evaluated by [`evaluate_auto_delegate`].
/// Unknown (`None`) or non-finite telemetry fails closed.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AutoDelegateResources {
    pub ram_pct: Option<f64>,
    pub disk_free_gb: Option<f64>,
    pub open_prs_in_repo: Option<u32>,
}

/// Online peer descriptor evaluated by [`evaluate_auto_delegate`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoDelegatePeer {
    pub peer_id: String,
    pub online: bool,
    #[serde(default)]
    pub is_self: bool,
}

impl From<&crate::live_routes::FleetPeer> for AutoDelegatePeer {
    fn from(peer: &crate::live_routes::FleetPeer) -> Self {
        let peer_id = if !peer.host.trim().is_empty() {
            peer.host.clone()
        } else {
            peer.hostname.clone()
        };
        Self {
            peer_id,
            online: peer.online,
            is_self: peer.is_self,
        }
    }
}

/// Pure, deterministic decision returned by [`evaluate_auto_delegate`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoDelegateDecision {
    pub allow_delegate: bool,
    pub mode: AutoDelegateMode,
    pub reason: String,
    pub target_local_host: bool,
    pub eligible_peers: Vec<String>,
    pub requires_action_confirmation: bool,
}

pub(crate) fn is_verification_category(category: &str) -> bool {
    let lower = category.trim().to_ascii_lowercase();
    lower == CATEGORY_TESTING_VERIFICATION || lower == "testing"
}

/// Pure, deterministic evaluator for Auto-Delegate mode, resource guards,
/// high-risk confirmation gating, and `FullFleet` peer-role filtering.
#[must_use]
pub fn evaluate_auto_delegate(
    policy: &AutoPolicy,
    resources: &AutoDelegateResources,
    classification: &ClassifyPromptResponse,
    online_peers: &[AutoDelegatePeer],
) -> AutoDelegateDecision {
    evaluate_delegate_resources(policy, resources, classification, online_peers, false)
}

pub(crate) fn evaluate_delegate_resources(
    policy: &AutoPolicy,
    resources: &AutoDelegateResources,
    classification: &ClassifyPromptResponse,
    online_peers: &[AutoDelegatePeer],
    read_only: bool,
) -> AutoDelegateDecision {
    evaluate_placement_resources(policy, resources, classification, online_peers, read_only, false)
}

pub(crate) fn evaluate_placement_resources(
    policy: &AutoPolicy,
    resources: &AutoDelegateResources,
    classification: &ClassifyPromptResponse,
    online_peers: &[AutoDelegatePeer],
    read_only: bool,
    peers_only: bool,
) -> AutoDelegateDecision {
    let is_high_risk = classification.risk_level == PolicyRiskLevel::High
        || classification.requires_action_confirmation;

    if policy.auto_delegate_mode == AutoDelegateMode::Off {
        return AutoDelegateDecision {
            allow_delegate: false,
            mode: AutoDelegateMode::Off,
            reason: "auto_delegate_off".to_owned(),
            target_local_host: false,
            eligible_peers: Vec::new(),
            requires_action_confirmation: is_high_risk,
        };
    }

    if is_high_risk {
        return AutoDelegateDecision {
            allow_delegate: false,
            mode: policy.auto_delegate_mode,
            reason: "high_risk_requires_confirmation".to_owned(),
            target_local_host: false,
            eligible_peers: Vec::new(),
            requires_action_confirmation: true,
        };
    }

    if policy.resource_guards.validate().is_err() {
        return AutoDelegateDecision {
            allow_delegate: false,
            mode: policy.auto_delegate_mode,
            reason: "invalid_resource_guards".to_owned(),
            target_local_host: false,
            eligible_peers: Vec::new(),
            requires_action_confirmation: false,
        };
    }

    let Some(ram_pct) = resources.ram_pct.filter(|v| v.is_finite() && *v >= 0.0) else {
        return AutoDelegateDecision {
            allow_delegate: false,
            mode: policy.auto_delegate_mode,
            reason: "ram_telemetry_unavailable".to_owned(),
            target_local_host: false,
            eligible_peers: Vec::new(),
            requires_action_confirmation: false,
        };
    };
    if ram_pct >= policy.resource_guards.max_ram_pct && !peers_only {
        return AutoDelegateDecision {
            allow_delegate: false,
            mode: policy.auto_delegate_mode,
            reason: "ram_limit_exceeded".to_owned(),
            target_local_host: false,
            eligible_peers: Vec::new(),
            requires_action_confirmation: false,
        };
    }

    let Some(disk_free_gb) = resources.disk_free_gb.filter(|v| v.is_finite() && *v >= 0.0) else {
        return AutoDelegateDecision {
            allow_delegate: false,
            mode: policy.auto_delegate_mode,
            reason: "disk_telemetry_unavailable".to_owned(),
            target_local_host: false,
            eligible_peers: Vec::new(),
            requires_action_confirmation: false,
        };
    };
    if disk_free_gb < policy.resource_guards.min_disk_free_gb {
        return AutoDelegateDecision {
            allow_delegate: false,
            mode: policy.auto_delegate_mode,
            reason: "disk_space_low".to_owned(),
            target_local_host: false,
            eligible_peers: Vec::new(),
            requires_action_confirmation: false,
        };
    }

    let Some(open_prs) = resources.open_prs_in_repo else {
        return AutoDelegateDecision {
            allow_delegate: false,
            mode: policy.auto_delegate_mode,
            reason: "open_prs_unavailable".to_owned(),
            target_local_host: false,
            eligible_peers: Vec::new(),
            requires_action_confirmation: false,
        };
    };
    if !read_only && open_prs >= policy.resource_guards.max_open_prs_per_repo {
        return AutoDelegateDecision {
            allow_delegate: false,
            mode: policy.auto_delegate_mode,
            reason: "open_prs_limit_reached".to_owned(),
            target_local_host: false,
            eligible_peers: Vec::new(),
            requires_action_confirmation: false,
        };
    }

    match policy.auto_delegate_mode {
        AutoDelegateMode::Off => unreachable!("handled above"),
        AutoDelegateMode::Smart => AutoDelegateDecision {
            allow_delegate: true,
            mode: AutoDelegateMode::Smart,
            reason: "smart_local_host_ok".to_owned(),
            target_local_host: true,
            eligible_peers: Vec::new(),
            requires_action_confirmation: false,
        },
        AutoDelegateMode::FullFleet => {
            let is_verification = is_verification_category(&classification.suggested_category);
            let mut eligible_peers = Vec::new();
            for peer in online_peers {
                if !peer.online || peer.is_self || !validate_peer_id(&peer.peer_id) {
                    continue;
                }
                let role = policy
                    .peer_roles
                    .get(&peer.peer_id)
                    .copied()
                    .unwrap_or_default();
                let eligible = match role {
                    PeerRole::TestGateOnly => is_verification,
                    PeerRole::FullWorker => true,
                };
                if eligible && !eligible_peers.contains(&peer.peer_id) {
                    eligible_peers.push(peer.peer_id.clone());
                }
            }
            let reason = if eligible_peers.is_empty() {
                "full_fleet_local_only"
            } else {
                "full_fleet_peers_selected"
            };
            AutoDelegateDecision {
                allow_delegate: true,
                mode: AutoDelegateMode::FullFleet,
                reason: reason.to_owned(),
                target_local_host: !peers_only,
                eligible_peers,
                requires_action_confirmation: false,
            }
        }
    }
}
