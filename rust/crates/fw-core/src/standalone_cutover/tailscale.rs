use std::collections::{BTreeMap, BTreeSet};

use super::validation::{
    blocker, format_optional_bool, format_optional_u64, is_valid_identifier, status_from_blockers,
};
use super::{
    BlockerKind, CheckId, CheckReport, CheckStatus, CutoverBlocker, CutoverPolicy,
    TailscaleDispatchProbe, TailscalePeerProbe, UNKNOWN_VALUE,
};

pub(super) fn evaluate_tailscale_dispatch(
    probe: &TailscaleDispatchProbe,
    policy: &CutoverPolicy,
) -> CheckReport {
    let mut blockers = Vec::new();
    let mut metrics = BTreeMap::new();

    metrics.insert(
        "tailscale_up".to_string(),
        format_optional_bool(probe.tailscale_up).to_string(),
    );
    metrics.insert(
        "min_reachable_peers".to_string(),
        policy.min_reachable_peers.to_string(),
    );

    if policy.min_reachable_peers == 0 {
        blockers.push(blocker(
            CheckId::TailscaleDispatch,
            "invalid_min_reachable_peers",
            BlockerKind::InvalidInput,
            None,
            "cutover policy must require at least 1 reachable Tailscale peer".to_string(),
        ));
    }

    match &probe.local_tailnet_ip {
        Some(ip) => {
            if is_valid_identifier(ip) {
                metrics.insert("local_tailnet_ip".to_string(), ip.clone());
            } else {
                metrics.insert("local_tailnet_ip".to_string(), UNKNOWN_VALUE.to_string());
                blockers.push(blocker(
                    CheckId::TailscaleDispatch,
                    "invalid_local_tailnet_ip",
                    BlockerKind::InvalidInput,
                    None,
                    "local_tailnet_ip is empty or contains whitespace/control characters"
                        .to_string(),
                ));
            }
        }
        None => {
            metrics.insert("local_tailnet_ip".to_string(), UNKNOWN_VALUE.to_string());
        }
    }

    match probe.tailscale_up {
        Some(true) => {}
        Some(false) => blockers.push(blocker(
            CheckId::TailscaleDispatch,
            "tailscale_down",
            BlockerKind::FailedCheck,
            None,
            "local Tailscale daemon is down".to_string(),
        )),
        None => blockers.push(blocker(
            CheckId::TailscaleDispatch,
            "tailscale_up_unknown",
            BlockerKind::UnknownProbe,
            None,
            "local Tailscale status probe is unknown".to_string(),
        )),
    }

    let summary_verified_reachable = match &probe.peers {
        None => {
            metrics.insert("total_peers".to_string(), UNKNOWN_VALUE.to_string());
            metrics.insert("reachable_peers".to_string(), UNKNOWN_VALUE.to_string());
            blockers.push(blocker(
                CheckId::TailscaleDispatch,
                "tailscale_peers_probe_unknown",
                BlockerKind::UnknownProbe,
                None,
                "Tailscale peer dispatch probe is unknown (not collected)".to_string(),
            ));
            None
        }
        Some(peers) => Some(evaluate_peer_list(
            peers,
            policy,
            &mut metrics,
            &mut blockers,
        )),
    };

    let status = status_from_blockers(&blockers);
    let summary = match status {
        CheckStatus::Pass => match summary_verified_reachable {
            Some((verified, 0)) => {
                format!("Tailscale up and {verified} peer(s) verified dispatch-reachable")
            }
            Some((verified, unprobed)) => format!(
                "Tailscale up and at least {verified} peer(s) verified dispatch-reachable ({unprobed} optional peer probe(s) unknown)"
            ),
            None => "Tailscale up and peer dispatch verified".to_string(),
        },
        CheckStatus::Fail => format!(
            "Tailscale peer dispatch blocked ({} blocker(s))",
            blockers.len()
        ),
        CheckStatus::Unknown => format!(
            "Tailscale peer dispatch status unknown ({} unread probe(s))",
            blockers.len()
        ),
    };

    CheckReport {
        id: CheckId::TailscaleDispatch,
        status,
        summary,
        metrics,
        blockers,
    }
}

fn evaluate_peer_list(
    peers: &[TailscalePeerProbe],
    policy: &CutoverPolicy,
    metrics: &mut BTreeMap<String, String>,
    blockers: &mut Vec<CutoverBlocker>,
) -> (usize, usize) {
    metrics.insert("total_peers".to_string(), peers.len().to_string());
    let mut seen_peers = BTreeSet::new();
    let mut verified_reachable = 0usize;
    let mut unprobed_peers = 0usize;
    let mut invalid_peer_entries = 0usize;

    for peer in peers {
        if !is_valid_identifier(&peer.peer_id) {
            invalid_peer_entries += 1;
            blockers.push(blocker(
                CheckId::TailscaleDispatch,
                "invalid_peer_id",
                BlockerKind::InvalidInput,
                None,
                "Tailscale peer probe has an empty, whitespace, or control-char peer_id"
                    .to_string(),
            ));
            continue;
        }

        let peer_key = peer.peer_id.to_ascii_lowercase();
        if !seen_peers.insert(peer_key) {
            invalid_peer_entries += 1;
            blockers.push(blocker(
                CheckId::TailscaleDispatch,
                "duplicate_peer_probe",
                BlockerKind::InvalidInput,
                Some(peer.peer_id.clone()),
                format!("duplicate Tailscale peer probe for '{}'", peer.peer_id),
            ));
            continue;
        }

        metrics.insert(
            format!("peer.{}.tailscale_reachable", peer.peer_id),
            format_optional_bool(peer.tailscale_reachable).to_string(),
        );
        metrics.insert(
            format!("peer.{}.dispatch_reachable", peer.peer_id),
            format_optional_bool(peer.dispatch_reachable).to_string(),
        );
        metrics.insert(
            format!("peer.{}.latency_ms", peer.peer_id),
            format_optional_u64(peer.latency_ms),
        );

        let ts_known_false = peer.tailscale_reachable == Some(false);
        let disp_known_false = peer.dispatch_reachable == Some(false);
        let any_unknown = peer.tailscale_reachable.is_none() || peer.dispatch_reachable.is_none();

        if peer.tailscale_reachable == Some(true) && peer.dispatch_reachable == Some(true) {
            verified_reachable += 1;
        } else if !ts_known_false && !disp_known_false && any_unknown {
            unprobed_peers += 1;
        }

        if peer.required {
            evaluate_required_peer(peer, blockers);
        }
    }

    let reachable_metric = if unprobed_peers > 0 || invalid_peer_entries > 0 {
        UNKNOWN_VALUE.to_string()
    } else {
        verified_reachable.to_string()
    };
    metrics.insert("reachable_peers".to_string(), reachable_metric);

    if policy.min_reachable_peers > 0 && verified_reachable < policy.min_reachable_peers {
        if verified_reachable.saturating_add(unprobed_peers) >= policy.min_reachable_peers {
            blockers.push(blocker(
                CheckId::TailscaleDispatch,
                "tailscale_reachable_peers_unknown",
                BlockerKind::UnknownProbe,
                None,
                format!(
                    "Tailscale peer dispatch reachability is unknown ({unprobed_peers} unprobed peer(s); need at least {})",
                    policy.min_reachable_peers
                ),
            ));
        } else {
            blockers.push(blocker(
                CheckId::TailscaleDispatch,
                "insufficient_reachable_tailscale_peers",
                BlockerKind::FailedCheck,
                None,
                format!(
                    "only {verified_reachable} Tailscale peer(s) verified for dispatch; need at least {}",
                    policy.min_reachable_peers
                ),
            ));
        }
    }
    (verified_reachable, unprobed_peers)
}

fn evaluate_required_peer(peer: &TailscalePeerProbe, blockers: &mut Vec<CutoverBlocker>) {
    match peer.tailscale_reachable {
        Some(true) => {}
        Some(false) => blockers.push(blocker(
            CheckId::TailscaleDispatch,
            "required_peer_tailscale_unreachable",
            BlockerKind::FailedCheck,
            Some(peer.peer_id.clone()),
            format!(
                "required Tailscale peer '{}' is unreachable over Tailscale",
                peer.peer_id
            ),
        )),
        None => blockers.push(blocker(
            CheckId::TailscaleDispatch,
            "required_peer_tailscale_unknown",
            BlockerKind::UnknownProbe,
            Some(peer.peer_id.clone()),
            format!(
                "required Tailscale peer '{}' reachability probe is unknown",
                peer.peer_id
            ),
        )),
    }

    match peer.dispatch_reachable {
        Some(true) => {}
        Some(false) => blockers.push(blocker(
            CheckId::TailscaleDispatch,
            "required_peer_dispatch_unreachable",
            BlockerKind::FailedCheck,
            Some(peer.peer_id.clone()),
            format!(
                "required Tailscale peer '{}' dispatch endpoint is unreachable",
                peer.peer_id
            ),
        )),
        None => blockers.push(blocker(
            CheckId::TailscaleDispatch,
            "required_peer_dispatch_unknown",
            BlockerKind::UnknownProbe,
            Some(peer.peer_id.clone()),
            format!(
                "required Tailscale peer '{}' dispatch probe is unknown",
                peer.peer_id
            ),
        )),
    }
}
