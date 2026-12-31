//! What onboarding reads from, and merges into, the balancer.

use super::*;
use crate::workload_balancer::WorkloadBalancer;
use fw_contract::onboarding::{
    ONBOARDING_SCHEMA_VERSION, PeerCapacity, PeerReadiness, PeerReadinessView, PeerRun, PeerRunner,
    PeerSharedProject,
};

impl WorkloadBalancer {
    /// Add and remove local tags in one write, keeping every other tag.
    pub(crate) fn merge_capabilities(
        &self,
        add: &[String],
        remove: &[String],
    ) -> Result<(), Response> {
        let unavailable = || error(503, "balance_policy_unavailable");
        let write = self.policy_write.lock().map_err(|_| unavailable())?;
        let mut policy = self.policy().map_err(|_| unavailable())?;
        let before = policy.local_capabilities.clone();
        policy.local_capabilities.retain(|tag| !remove.contains(tag));
        for tag in add {
            if !policy.local_capabilities.contains(tag) {
                policy.local_capabilities.push(tag.clone());
            }
        }
        if policy.local_capabilities == before {
            return Ok(());
        }
        if !policy.valid() {
            return Err(error(422, "invalid_balance_policy"));
        }
        self.replace_policy(&write, &policy).map_err(|_| unavailable())
    }

    /// The linked computer's current shared projects. `None` without a fresh report.
    pub(crate) fn peer_projects(&self, name: &str) -> Option<Vec<SharedProject>> {
        self.cache().fresh(name).map(|report| report.projects.clone())
    }

    /// Available runners and recent workers, kept apart.
    pub(crate) fn readiness(&self) -> PeerReadinessView {
        self.refresh_links();
        let cache = self.cache();
        let peers = cache
            .links
            .iter()
            .map(|(name, link)| {
                let report = cache.fresh(name);
                let status = match (&link.session, report) {
                    (None, _) => "login_required",
                    (_, Some(_)) => "online",
                    _ => "offline",
                };
                readiness(name, status, report)
            })
            .collect();
        PeerReadinessView { schema_version: ONBOARDING_SCHEMA_VERSION, peers }
    }
}

fn readiness(name: &str, status: &str, report: Option<&Report>) -> PeerReadiness {
    // A runner needs both an eligible provider tag and at least one allowed model.
    let offers = |provider: &str| {
        report.is_some_and(|r| {
            r.results && r.capacity.capabilities.iter().any(|c| {
                c.strip_prefix("provider:") == Some(provider)
            })
        })
    };
    let models: BTreeMap<String, Vec<String>> = report
        .map(|r| r.models.iter().map(|(p, ids)| (p.clone(), ids.to_vec())).collect())
        .unwrap_or_default();
    PeerReadiness {
        node_id: name.into(),
        status: status.into(),
        results: report.is_some_and(|r| r.results),
        capacity: report.map(|r| PeerCapacity {
            ram_pct: r.capacity.ram_pct,
            cpu_pct: r.capacity.cpu_pct,
            active_heavy_jobs: r.capacity.active_heavy_jobs,
            capabilities: r.capacity.capabilities.clone(),
        }),
        agents: models
            .iter()
            .filter(|(provider, ids)| !ids.is_empty() && offers(provider))
            .map(|(provider, ids)| PeerRunner { provider: provider.clone(), models: ids.clone() })
            .collect(),
        models,
        projects: report
            .into_iter()
            .flat_map(|r| &r.projects)
            .map(|p| PeerSharedProject {
                id: p.id.clone(),
                name: p.name.clone(),
                repo_tag: p.repo_tag.clone(),
            })
            .collect(),
        runs: report
            .into_iter()
            .flat_map(|r| &r.agents)
            .map(|a| PeerRun {
                id: a.id.clone(),
                parent_thread_id: a.parent_thread_id.clone(),
                provider: a.provider.clone(),
                model: a.model.clone(),
                state: a.state.as_str().into(),
                updated_at: a.updated_at.clone(),
            })
            .collect(),
    }
}

#[cfg(test)]
impl WorkloadBalancer {
    /// Record a report this computer received from `endpoint`, and keep background refreshes off.
    pub(crate) fn simulated_report(&self, endpoint: PeerEndpoint, bytes: Vec<u8>) {
        let mut cache = self.cache();
        for linked in [true, false] {
            cache.refresh_state(linked).running = true;
        }
        cache.observe(endpoint, Some((200, bytes)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_idle_computer_offers_runners_without_inventing_workers() {
        let root = crate::storage::tests::temp_root("fw-readiness");
        let balancer = WorkloadBalancer::new(root.clone());
        balancer.simulated_link();
        let view = balancer.readiness();
        let peer = &view.peers[0];
        assert_eq!((peer.status.as_str(), peer.results), ("online", true));
        assert!(peer.agents.iter().any(|r| r.provider == "codex" && !r.models.is_empty()));
        let wire = serde_json::json!(balancer.cache().fresh(&peer.node_id).unwrap());
        let mut idle: Report = serde_json::from_value(wire).unwrap();
        assert_eq!(peer.runs.len(), idle.agents.len());

        // Empty model lists and missing provider tags are not runners.
        idle.agents.clear();
        for ids in idle.models.values_mut() {
            ids.clear();
        }
        let idle = readiness("linked.example.org", "online", Some(&idle));
        assert!(idle.agents.is_empty() && idle.runs.is_empty());
        assert!(readiness("linked.example.org", "offline", None).capacity.is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn merging_capabilities_keeps_the_owners_tags() {
        let root = crate::storage::tests::temp_root("fw-merge-caps");
        let balancer = WorkloadBalancer::new(root.clone());
        let list = |values: &[&str]| values.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>();
        balancer.merge_capabilities(&list(&["gpu", "provider:codex"]), &[]).unwrap();
        balancer.merge_capabilities(&list(&["provider:codex"]), &[]).unwrap();
        assert_eq!(balancer.local_capabilities().unwrap(), list(&["gpu", "provider:codex"]));
        balancer.merge_capabilities(&[], &list(&["provider:codex", "missing"])).unwrap();
        assert_eq!(balancer.local_capabilities().unwrap(), list(&["gpu"]));
        std::fs::remove_dir_all(root).unwrap();
    }
}
