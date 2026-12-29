use super::*;

pub use crate::ports::sharing::{
    FleetCapability, FleetSharingConfig, FleetSharingPatch, LEASE_LEADER, LOCAL_MAIN,
    PeerSharingOverrides,
    PeerSharingOverridesPatch,
};
impl FleetSharingConfig {
    /// Merge the plain fields. The store merges `local_llms` and `peers`, which touch other settings.
    pub(super) fn merge_fields(&mut self, patch: &FleetSharingPatch) {
        for (field, value) in [
            (&mut self.rag, patch.rag),
            (&mut self.skills, patch.skills),
            (&mut self.services, patch.services),
            (&mut self.schedules, patch.schedules),
            (&mut self.updates, patch.updates),
        ] {
            *field = value.unwrap_or(*field);
        }
        if let Some(ids) = &patch.shared_project_ids {
            self.shared_project_ids.clone_from(ids);
        }
        if let Some(main) = &patch.backlog_main {
            self.backlog_main = main.as_deref().map(str::to_ascii_lowercase);
        }
    }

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
                backlog_main: None,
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
        if self.backlog_main.as_deref().is_some_and(|name| {
            name != LOCAL_MAIN
                && name != LEASE_LEADER
                && !crate::workload_balancer::linked::valid_host(name)
        }) {
            return Err(ToggleError::InvalidInput("invalid_backlog_main"));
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

impl ToggleStore {
    /// Add and remove shared projects in one write, keeping every other setting.
    pub(crate) fn merge_shared_projects(
        &self,
        add: &[String],
        remove: &[String],
        now_ms: i64,
    ) -> Result<(), ToggleError> {
        let guard = self.write_guard()?;
        let policy = self.policy()?;
        let mut next = self.load_with_policy(policy.as_ref())?;
        let ids = &mut next.fleet_sharing.shared_project_ids;
        let before = ids.clone();
        ids.retain(|id| !remove.contains(id));
        for id in add {
            if !ids.contains(id) {
                ids.push(id.clone());
            }
        }
        if *ids == before {
            return Ok(());
        }
        self.commit(&guard, next, policy.as_ref(), now_ms, |_| Ok(None)).map(drop)
    }
}
