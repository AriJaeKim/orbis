//! Bounded DERP dispatch penalty and per-peer asleep exponential jitter backoff.
#![forbid(unsafe_code)]

use super::{
    BalanceDecision, BalancePolicy, LOAD_COMPONENTS, NodeCapacitySample, PERCENT_SCALE,
    valid_weight,
};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

/// Bounded load-score penalty applied to DERP-relayed peers so direct LAN peers win ties.
pub(crate) const DERP_DISPATCH_PENALTY_POINTS: f64 = 12.0;
/// Initial asleep-peer backoff floor (`5 s`).
pub(crate) const ASLEEP_BACKOFF_MIN_SECS: u64 = 5;
/// Maximum asleep-peer backoff ceiling (`60 s`).
pub(crate) const ASLEEP_BACKOFF_MAX_SECS: u64 = 60;
const ASLEEP_JITTER_PCT: u64 = 20;
const MAX_BACKOFF_ENTRIES: usize = 64;

#[must_use]
pub(crate) fn derp_penalty(is_derp_relayed: bool) -> f64 {
    if is_derp_relayed {
        DERP_DISPATCH_PENALTY_POINTS
    } else {
        0.0
    }
}

pub(super) fn ranked_nodes_with_derp<'a>(
    policy: &BalancePolicy,
    nodes: &'a [NodeCapacitySample],
    requirements: &[String],
    allow_scale_up: bool,
    derp_peers: &BTreeMap<String, bool>,
) -> Vec<(&'a NodeCapacitySample, f64)> {
    let score = |node: &NodeCapacitySample| {
        let (ram, cpu) = (node.ram_pct?, node.cpu_pct?);
        if !node.reachable
            || !valid_weight(node.weight)
            || !requirements.iter().all(|req| node.capabilities.contains(req))
        {
            return None;
        }
        let scaling = policy.node_slots(&node.node_id, Some(ram), Some(cpu), allow_scale_up, true);
        if scaling.gated || node.active_heavy_jobs >= scaling.effective_slots {
            return None;
        }
        let jobs_pct =
            PERCENT_SCALE * node.active_heavy_jobs as f64 / scaling.effective_slots as f64;
        let derp = derp_penalty(derp_peers.get(&node.node_id).copied().unwrap_or(false));
        Some(
            (ram + cpu + jobs_pct) / (LOAD_COMPONENTS * node.weight)
                + policy.anti_pin_spread_penalty * f64::from(node.recent_dispatches)
                + derp,
        )
    };
    let mut selected: Vec<_> = nodes
        .iter()
        .filter_map(|node| score(node).map(|score| (node, score)))
        .collect();
    selected.sort_by(|(a, a_score), (b, b_score)| {
        a_score
            .total_cmp(b_score)
            .then_with(|| a.node_id.cmp(&b.node_id))
    });
    selected
}

pub(super) fn decision(ranked: &[(&NodeCapacitySample, f64)], checked: usize) -> BalanceDecision {
    match ranked.first().copied() {
        Some((node, score)) => BalanceDecision::Selected {
            node_id: node.node_id.clone(),
            score,
            reason: "lowest_weighted_load",
        },
        None => BalanceDecision::Saturated {
            reason: "no_reachable_node_with_verified_capacity_and_capabilities",
            candidates_checked: checked,
        },
    }
}

#[derive(Clone, Debug)]
struct BackoffEntry {
    consecutive_failures: u32,
    next_probe_at: Instant,
}

/// Tracks per-peer exponential jitter backoff (`5 s -> 60 s`) for unreachable/asleep peers.
#[derive(Default)]
pub(crate) struct PeerBackoffTracker {
    entries: BTreeMap<String, BackoffEntry>,
}

fn jitter_basis_points(name: &str, failures: u32) -> i64 {
    // Deterministic FNV-1a mix so distinct peers desynchronize without RNG syscalls.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in name.bytes().chain(failures.to_le_bytes()) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    let span = (ASLEEP_JITTER_PCT * 2) + 1;
    (hash % span) as i64 - ASLEEP_JITTER_PCT as i64
}

pub(crate) fn asleep_backoff_delay(name: &str, consecutive_failures: u32) -> Duration {
    let exp = consecutive_failures.saturating_sub(1).min(4);
    let base_secs = ASLEEP_BACKOFF_MIN_SECS
        .saturating_mul(1u64 << exp)
        .min(ASLEEP_BACKOFF_MAX_SECS);
    let base_ms = base_secs * 1_000;
    let delta_pct = jitter_basis_points(name, consecutive_failures);
    let jittered_ms = ((base_ms as i64) * (100 + delta_pct)) / 100;
    let min_ms = (ASLEEP_BACKOFF_MIN_SECS * 1_000) as i64;
    let max_ms = (ASLEEP_BACKOFF_MAX_SECS * 1_000) as i64;
    Duration::from_millis(jittered_ms.clamp(min_ms, max_ms) as u64)
}

impl PeerBackoffTracker {
    pub(crate) fn is_due(&self, name: &str, now: Instant) -> bool {
        self.entries
            .get(name)
            .is_none_or(|entry| now >= entry.next_probe_at)
    }

    pub(crate) fn record_success(&mut self, name: &str) {
        self.entries.remove(name);
    }

    pub(crate) fn record_failure(&mut self, name: &str, now: Instant) -> Duration {
        if !self.entries.contains_key(name)
            && self.entries.len() >= MAX_BACKOFF_ENTRIES
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.next_probe_at)
                .map(|(k, _)| k.clone())
        {
            self.entries.remove(&oldest);
        }
        let failures = self
            .entries
            .get(name)
            .map_or(0, |e| e.consecutive_failures)
            .saturating_add(1);
        let delay = asleep_backoff_delay(name, failures);
        self.entries.insert(
            name.to_owned(),
            BackoffEntry {
                consecutive_failures: failures,
                next_probe_at: now + delay,
            },
        );
        delay
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workload_balancer::{PeerConfig, PeerEndpoint, WorkloadBalancer};

    fn sample(id: &str, ram: f64, cpu: f64) -> NodeCapacitySample {
        NodeCapacitySample {
            node_id: id.into(),
            reachable: true,
            ram_pct: Some(ram),
            cpu_pct: Some(cpu),
            active_heavy_jobs: 0,
            capabilities: vec!["provider:codex".into()],
            weight: 1.0,
            recent_dispatches: 0,
        }
    }

    #[test]
    fn direct_lan_peer_beats_derp_relayed_peer_with_bounded_penalty() {
        let policy = BalancePolicy::default();
        // Equal load: direct LAN peer must be preferred over DERP-relayed peer.
        let equal = [
            sample("a-derp.net.ts.net", 25.0, 25.0),
            sample("z-lan.net.ts.net", 25.0, 25.0),
        ];
        let derp = BTreeMap::from([
            ("a-derp.net.ts.net".into(), true),
            ("z-lan.net.ts.net".into(), false),
        ]);
        let ranked = ranked_nodes_with_derp(&policy, &equal, &[], true, &derp);
        assert!(matches!(
            decision(&ranked, equal.len()),
            BalanceDecision::Selected { node_id, .. } if node_id == "z-lan.net.ts.net"
        ));
        assert!((ranked[1].1 - ranked[0].1 - DERP_DISPATCH_PENALTY_POINTS).abs() < 1e-6);

        // Heavily loaded direct peer still spills over to an idle DERP peer (bounded penalty).
        let overloaded = [
            sample("a-derp.net.ts.net", 10.0, 10.0),
            sample("z-lan.net.ts.net", 75.0, 75.0),
        ];
        let ranked_spill = ranked_nodes_with_derp(&policy, &overloaded, &[], true, &derp);
        assert!(matches!(
            decision(&ranked_spill, overloaded.len()),
            BalanceDecision::Selected { node_id, .. } if node_id == "a-derp.net.ts.net"
        ));
    }

    #[test]
    fn asleep_peer_backoff_grows_exponentially_with_jitter_and_resets_on_success() {
        let mut tracker = PeerBackoffTracker::default();
        let t0 = Instant::now();
        let d1 = tracker.record_failure("asleep-a.net.ts.net", t0);
        let d2 = tracker.record_failure("asleep-a.net.ts.net", t0 + d1);
        let d3 = tracker.record_failure("asleep-a.net.ts.net", t0 + d1 + d2);
        let d4 = tracker.record_failure("asleep-a.net.ts.net", t0 + d1 + d2 + d3);
        let d5 = tracker.record_failure("asleep-a.net.ts.net", t0 + d1 + d2 + d3 + d4);
        let d6 = tracker.record_failure("asleep-a.net.ts.net", t0 + d1 + d2 + d3 + d4 + d5);

        for d in [d1, d2, d3, d4, d5, d6] {
            assert!(d >= Duration::from_secs(ASLEEP_BACKOFF_MIN_SECS), "{d:?}");
            assert!(d <= Duration::from_secs(ASLEEP_BACKOFF_MAX_SECS), "{d:?}");
        }
        assert!(d1 <= Duration::from_secs(6));
        assert!(d2 > d1);
        assert!(d3 > d2);
        assert!(d5 >= Duration::from_secs(48));
        assert!(d6 >= Duration::from_secs(48));

        // Still backed off before deadline, due at/after deadline.
        let last_start = t0 + d1 + d2 + d3 + d4 + d5;
        assert!(!tracker.is_due("asleep-a.net.ts.net", last_start + Duration::from_secs(1)));
        assert!(tracker.is_due("asleep-a.net.ts.net", last_start + d6));

        // Different peers jitter independently.
        let mut delays = std::collections::BTreeSet::new();
        for i in 0..8 {
            delays.insert(asleep_backoff_delay(&format!("peer-{i}.net.ts.net"), 3));
        }
        assert!(delays.len() > 1, "expected jitter across peers: {delays:?}");

        // Recovery resets backoff immediately.
        tracker.record_success("asleep-a.net.ts.net");
        assert!(tracker.is_due("asleep-a.net.ts.net", t0));
    }

    #[test]
    fn asleep_peers_in_backoff_do_not_spawn_refresh_threads() {
        let root = crate::storage::tests::temp_root("fw-asleep-backoff-skip");
        let balancer = WorkloadBalancer::new(root.clone());
        let endpoint = PeerEndpoint {
            session: None,
            name: "asleep.net.ts.net".into(),
            ip: "100.64.0.99".into(),
            config: PeerConfig { port: 8444 },
        };
        {
            let mut cache = balancer.peers.lock().unwrap();
            cache.backoff.record_failure(&endpoint.name, Instant::now());
        }
        balancer.refresh(vec![endpoint], false);
        let cache = balancer.peers.lock().unwrap();
        assert!(!cache.fleet_refresh.running);
        assert!(cache.fleet_refresh.last.is_none());
        drop(cache);
        let _ = std::fs::remove_dir_all(root);
    }
}
