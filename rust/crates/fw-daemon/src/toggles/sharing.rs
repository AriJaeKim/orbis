use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;
/// Capabilities governed by the per-machine Tailscale fleet sharing matrix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FleetCapability {
    LocalLlms,
    Rag,
    Skills,
    Services,
    Schedules,
    Updates,
}

/// Per-machine capability overrides (`None` inherits the global default).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerSharingOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_llms: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rag: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub services: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedules: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updates: Option<bool>,
}

impl PeerSharingOverrides {
    /// Return `true` when no per-capability overrides are set.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.local_llms.is_none()
            && self.rag.is_none()
            && self.skills.is_none()
            && self.services.is_none()
            && self.schedules.is_none()
            && self.updates.is_none()
    }

    #[must_use]
    pub(crate) fn get(&self, cap: FleetCapability) -> Option<bool> {
        match cap {
            FleetCapability::LocalLlms => self.local_llms,
            FleetCapability::Rag => self.rag,
            FleetCapability::Skills => self.skills,
            FleetCapability::Services => self.services,
            FleetCapability::Schedules => self.schedules,
            FleetCapability::Updates => self.updates,
        }
    }
}

/// `backlog_main` value of the computer that owns the shared backlog.
pub const LOCAL_MAIN: &str = "local";
/// `backlog_main` value that lets the failover lease owner grant claims.
pub const LEASE_LEADER: &str = "lease_leader";

impl FleetSharingConfig {
    /// Require explicit per-peer enrollment even when services default to on.
    pub(crate) fn shares_metadata(&self, peer: &str) -> bool {
        !peer.is_empty()
            && self.validate().is_ok()
            && self.effective(&[peer], FleetCapability::Services)
            && self.peers.iter().any(|(name, settings)| {
                name.eq_ignore_ascii_case(peer) && settings.services == Some(true)
            })
    }
}

/// Global and per-machine Tailscale fleet sharing matrix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FleetSharingConfig {
    /// Local projects available to authenticated read-only peer handoffs.
    #[serde(default)]
    pub shared_project_ids: Vec<String>,
    #[serde(default = "default_true")]
    pub local_llms: bool,
    #[serde(default = "default_true")]
    pub rag: bool,
    #[serde(default = "default_true")]
    pub skills: bool,
    #[serde(default = "default_true")]
    pub services: bool,
    #[serde(default = "default_true")]
    pub schedules: bool,
    #[serde(default = "default_true")]
    pub updates: bool,
    #[serde(default)]
    pub peers: BTreeMap<String, PeerSharingOverrides>,
    /// The one computer that grants backlog leases: `local`, or the name of a linked peer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backlog_main: Option<String>,
}

impl Default for FleetSharingConfig {
    fn default() -> Self {
        Self {
            shared_project_ids: Vec::new(),
            local_llms: true,
            rag: true,
            skills: true,
            services: true,
            schedules: true,
            updates: true,
            peers: BTreeMap::new(),
            backlog_main: None,
        }
    }
}

pub(crate) fn default_true() -> bool {
    true
}

pub(crate) fn deserialize_double_option<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Some(Option::<T>::deserialize(deserializer)?))
}


/// Partial per-machine capability override update (`None` clears an override back to inherit).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerSharingOverridesPatch {
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub local_llms: Option<Option<bool>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub rag: Option<Option<bool>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub skills: Option<Option<bool>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub services: Option<Option<bool>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub schedules: Option<Option<bool>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub updates: Option<Option<bool>>,
}

/// Partial update payload for `fleet_sharing` in `POST` / `PATCH /v1/toggles`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FleetSharingPatch {
    #[serde(default)]
    pub shared_project_ids: Option<Vec<String>>,
    #[serde(default)]
    pub local_llms: Option<bool>,
    #[serde(default)]
    pub rag: Option<bool>,
    #[serde(default)]
    pub skills: Option<bool>,
    #[serde(default)]
    pub services: Option<bool>,
    #[serde(default)]
    pub schedules: Option<bool>,
    #[serde(default)]
    pub updates: Option<bool>,
    #[serde(default)]
    pub peers: Option<BTreeMap<String, Option<PeerSharingOverridesPatch>>>,
    /// `null` clears the setting.
    #[serde(
        default,
        deserialize_with = "deserialize_double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub backlog_main: Option<Option<String>>,
}
