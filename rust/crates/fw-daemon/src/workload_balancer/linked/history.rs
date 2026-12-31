use super::*;

// Keep only the rows validated for this request. Fleet sampling may evict the
// capacity observation while the linked request is on the wire.
pub(in crate::workload_balancer) struct AgentHistory {
    pub(in crate::workload_balancer) tag: String,
    agents: Vec<Agent>,
}

impl PeerCache {
    pub(in crate::workload_balancer) fn agent_history(
        &self,
        endpoint: &PeerEndpoint,
    ) -> Option<AgentHistory> {
        if self.links.get(&endpoint.name) != Some(endpoint) {
            return None;
        }
        let report = self.fresh(&endpoint.name)?;
        (!report.agents.is_empty()).then(|| AgentHistory {
            tag: report.agents_tag(),
            agents: report.agents.clone(),
        })
    }
}

pub(super) fn decode(bytes: &[u8], previous: Option<AgentHistory>) -> Option<Report> {
    let mut r: Report = serde_json::from_slice(bytes).ok()?;
    if let Some(tag) = r.agents_unchanged.take() {
        let cached = previous?;
        if !r.agents.is_empty() || cached.tag != tag {
            return None;
        }
        r.agents = cached.agents;
    }
    (r.schema_version == SCHEMA_VERSION
        && valid_capabilities(&r.capacity.capabilities)
        && r.agents.len() <= MAX_AGENTS
        && r.agents.iter().all(Agent::valid)
        && r.projects.len() <= 64
        && r.projects.iter().all(SharedProject::valid)
        && r.models.len() <= MAX_CAPABILITIES
        && r.models.iter().all(|(p, ids)| {
            p.len() <= 64 && ids.len() <= MAX_AGENTS && ids.iter().all(|m| m.len() <= 256)
        }))
    .then_some(r)
}
