use super::*;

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
    fn get(&self, cap: FleetCapability) -> Option<bool> {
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
        }
    }
}

impl FleetSharingConfig {
    /// A missing file uses the store's defaults. An absent or failed store never grants sharing.
    pub(crate) fn from_store(store: Option<&ToggleStore>) -> Self {
        store
            .and_then(|s| s.load().ok())
            .map(|state| state.fleet_sharing)
            .unwrap_or_else(|| Self {
                shared_project_ids: Vec::new(),
                local_llms: false,
                rag: false,
                skills: false,
                services: false,
                schedules: false,
                updates: false,
                peers: Default::default(),
            })
    }

    /// Failover transfers ownership of both queues. Inherited routing defaults
    /// alone must never enroll a previously linked machine.
    pub(crate) fn failover_peer(&self, name: &str, ip: &str) -> bool {
        let keys = [name, ip];
        self.effective(&keys, FleetCapability::Services)
            && self.effective(&keys, FleetCapability::Schedules)
            && self.peers.iter().any(|(key, p)| {
                keys.iter().any(|id| id.eq_ignore_ascii_case(key)) && p.schedules == Some(true)
            })
    }

    /// Validate peer override count and peer keys.
    pub fn validate(&self) -> Result<(), ToggleError> {
        if self.shared_project_ids.len() > 64
            || self.shared_project_ids.iter().any(|id| {
                crate::threads::validate_project_id(id).is_err()
                    || crate::design_docs::validate_project_id(id).is_err()
            })
        {
            return Err(ToggleError::InvalidInput("invalid_shared_projects"));
        }
        if self.peers.len() > MAX_FLEET_SHARING_PEERS {
            return Err(ToggleError::InvalidInput("too_many_peers"));
        }
        for key in self.peers.keys() {
            if !validate_peer_key(key) {
                return Err(ToggleError::InvalidInput("invalid_peer_key"));
            }
        }
        Ok(())
    }

    /// Return the global default for `cap`.
    #[must_use]
    pub fn global(&self, cap: FleetCapability) -> bool {
        match cap {
            FleetCapability::LocalLlms => self.local_llms,
            FleetCapability::Rag => self.rag,
            FleetCapability::Skills => self.skills,
            FleetCapability::Services => self.services,
            FleetCapability::Schedules => self.schedules,
            FleetCapability::Updates => self.updates,
        }
    }

    /// Resolve effective sharing for `cap` across ordered `peer_keys` (`dns_name`, `host`),
    /// falling back to the global default.
    #[must_use]
    pub fn effective(&self, peer_keys: &[&str], cap: FleetCapability) -> bool {
        for key in peer_keys {
            if key.is_empty() {
                continue;
            }
            if let Some(val) = self.peers.get(*key).and_then(|o| o.get(cap)) {
                return val;
            }
            let lower = key.to_ascii_lowercase();
            if let Some(val) = self.peers.get(&lower).and_then(|o| o.get(cap)) {
                return val;
            }
            if let Some(val) = self
                .peers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(key))
                .and_then(|(_, o)| o.get(cap))
            {
                return val;
            }
        }
        self.global(cap)
    }

    /// Resolve effective `local_llms` sharing for a single peer identifier.
    #[must_use]
    pub fn effective_local_llms_for_peer(&self, peer_id: &str) -> bool {
        self.effective(&[peer_id], FleetCapability::LocalLlms)
    }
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
}

impl FleetSharingPatch {
    /// Validate peer count and peer keys in the patch.
    pub fn validate(&self) -> Result<(), ToggleError> {
        if let Some(ref peers) = self.peers {
            if peers.len() > MAX_FLEET_SHARING_PEERS {
                return Err(ToggleError::InvalidInput("too_many_peers"));
            }
            for key in peers.keys() {
                if !validate_peer_key(key) {
                    return Err(ToggleError::InvalidInput("invalid_peer_key"));
                }
            }
        }
        Ok(())
    }
}
