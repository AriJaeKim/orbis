//! A claim that a linked computer forwards to this lease holder. Answering it
//! replicates to successors, so socket requests run on a bounded worker.
use super::*;

pub(super) const QUERY: &str = "scope=backlog_claim";

/// Checks the sender, then makes the claim under its linked name.
pub(in crate::http) fn receive(
    head: &Head<'_>,
    token: Option<&BearerToken>,
    balancer: &WorkloadBalancer,
    toggles: Option<&ToggleStore>,
    live: Option<&LiveServices>,
    verified: Option<&crate::peer_identity::VerifiedPeerRequest>,
) -> Response {
    let sharing = crate::toggles::FleetSharingConfig::from_store(toggles);
    let Some(names) = allowed_inbound_links(token, balancer, live, &sharing, false) else {
        return error(403, "service_sharing_disabled");
    };
    let handle = || -> Result<Response, Response> {
        auth::peer_id(head).ok_or_else(|| error(403, "peer_session_required"))?;
        let [name] = names.as_slice() else { return Err(error(403, "unlinked_peer")) };
        peer_verify::check_sender(toggles, verified, name, head)?;
        let store = toggles.ok_or_else(|| error(503, "backlog_unavailable"))?;
        let projects = shared_projects(toggles, &sharing.shared_project_ids)?;
        Ok(crate::backlog::receive(store, balancer, name, &projects, head.body))
    };
    handle().unwrap_or_else(|response| response)
}

pub(in crate::http) fn forwarded(head: &Head<'_>) -> bool {
    head.method == "POST" && head.query == Some(QUERY)
}
