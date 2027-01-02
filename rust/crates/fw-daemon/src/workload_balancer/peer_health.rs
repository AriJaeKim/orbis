//! DERP-aware peer selection and asleep-peer exponential jitter backoff.
#![forbid(unsafe_code)]

use super::{
    BalanceDecision, BalancePolicy, NodeCapacitySample, PERCENT_SCALE, PlacementDemand,
    host_limits::{NodeDiskTelemetry, REFERENCE_DISK_HEADROOM_GB},
    valid_weight,
};
use crate::live_routes::TailscalePeersBackend;
use fw_core::drfh::{rank_hosts, score_order_key};
use std::{
    cell::Cell,
    cmp::Reverse,
    collections::BTreeMap,
    sync::{LazyLock, Mutex},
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

// Use the sampler cadence for decay and its freshness limit for eviction.
const DECAY: Duration = super::PEER_REFRESH_INTERVAL;
const MAX_AGE: Duration = super::MAX_PEER_SAMPLE_AGE;
const HISTORY_LIMIT: usize = 128;
// A 24 ms difference at idle offsets the existing 12-point DERP penalty.
const MS_PER_LOAD_POINT: f64 = 2.0;
const MAX_RTT_PENALTY: f64 = 30.0;

#[derive(Clone, Copy)]
struct PeakEwma {
    peak_ms: f64,
    last_ms: f64,
    at: Instant,
}

impl PeakEwma {
    fn estimate(&self, now: Instant) -> Option<f64> {
        let age = now.saturating_duration_since(self.at);
        if age >= MAX_AGE {
            return None;
        }
        let weight = (-age.as_secs_f64() / DECAY.as_secs_f64()).exp();
        Some(self.last_ms + (self.peak_ms - self.last_ms) * weight)
    }

    fn observe(&mut self, ms: f64, now: Instant) {
        // Take spikes immediately. A lower sample pulls the peak down exponentially.
        let age = now.saturating_duration_since(self.at);
        let weight = (-age.as_secs_f64() / DECAY.as_secs_f64()).exp();
        self.peak_ms = ms + (self.peak_ms - ms).max(0.0) * weight;
        self.last_ms = ms;
        self.at = now;
    }
}

type History = BTreeMap<String, PeakEwma>;
static LATENCIES: LazyLock<Mutex<History>> = LazyLock::new(Mutex::default);

pub(super) fn forget_latency(name: &str) {
    LATENCIES.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(name);
}

fn observe(history: &mut History, id: &str, elapsed: Duration, now: Instant) {
    if elapsed.is_zero() || id.is_empty() {
        return;
    }
    let ms = elapsed.as_secs_f64() * 1000.0;
    history.retain(|_, sample| now.saturating_duration_since(sample.at) < MAX_AGE);
    if let Some(sample) = history.get_mut(id) {
        sample.observe(ms, now);
    } else if history.len() < HISTORY_LIMIT {
        history.insert(
            id.to_owned(),
            PeakEwma {
                peak_ms: ms,
                last_ms: ms,
                at: now,
            },
        );
    }
}

// The synchronous sampler runs one exchange at a time on its own thread.
// Unrelated RPCs cannot publish a sample; a new exchange replaces the mark.
thread_local! {
    static EXCHANGE_START: Cell<Option<(String, Instant)>> = const { Cell::new(None) };
}

impl TailscalePeersBackend {
    pub(crate) fn begin_peer_exchange(name: String) {
        EXCHANGE_START.set(Some((name, Instant::now())));
    }
}

fn finish_probe(name: &str) {
    if let Some((id, started)) = EXCHANGE_START.take()
        && id.eq_ignore_ascii_case(name.trim_end_matches('.'))
    {
        let now = Instant::now();
        let mut history = LATENCIES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        observe(
            &mut history,
            &id,
            now.saturating_duration_since(started),
            now,
        );
    }
}

type Ranked<'a> = (&'a NodeCapacitySample, f64);

fn choose_peer(
    ranked: &mut [Ranked<'_>],
    mesh: &BTreeMap<String, bool>,
    history: &History,
    now: Instant,
    draw: u64,
) {
    // Sample distinct eligible mesh peers only. The local and linked candidates
    // still compete on policy score and remain available for failover.
    let peers: Vec<_> = ranked
        .iter()
        .enumerate()
        .filter_map(|(i, (node, _))| mesh.contains_key(&node.node_id).then_some(i))
        .collect();
    let n = peers.len();
    if n < 2 {
        return;
    }
    let first = (draw as u32 as usize) % n;
    let second = ((draw >> 32) as usize) % (n - 1);
    let a = peers[first];
    let b = peers[second + usize::from(second >= first)];
    let cost = |(node, load): Ranked<'_>| {
        let ms = history.get(&node.node_id)?.estimate(now)?;
        let penalty = ms * (1.0 + node.active_heavy_jobs as f64) / MS_PER_LOAD_POINT;
        Some(load + penalty.min(MAX_RTT_PENALTY))
    };
    // Compare like with like. A cold peer has no measured RTT, not zero RTT.
    let mut winner = a.min(b);
    if let (Some(left), Some(right)) = (cost(ranked[a]), cost(ranked[b]))
        && left != right
    {
        winner = if left < right { a } else { b };
    }
    if let Some(other) = ranked
        .iter()
        .position(|(node, _)| !mesh.contains_key(&node.node_id))
        && ranked[other].1 <= ranked[winner].1
    {
        winner = other;
    }
    ranked[..=winner].rotate_right(1);
}

pub(super) fn ranked_nodes_with_derp<'a>(
    policy: &BalancePolicy,
    nodes: &'a [NodeCapacitySample],
    requirements: &[String],
    allow_scale_up: bool,
    derp_peers: &BTreeMap<String, bool>,
    demand: PlacementDemand,
    local_disk: NodeDiskTelemetry,
) -> Vec<(&'a NodeCapacitySample, f64)> {
    let mut eligible = Vec::with_capacity(nodes.len());
    for node in nodes {
        let (Some(ram), Some(cpu)) = (node.ram_pct, node.cpu_pct) else { continue };
        if !node.reachable
            || !valid_weight(node.weight)
            || !requirements.iter().all(|req| node.capabilities.contains(req))
        {
            continue;
        }
        let node_disk = if node.node_id == "local" {
            local_disk
        } else {
            NodeDiskTelemetry::Unknown
        };
        if matches!(node_disk, NodeDiskTelemetry::Gated) {
            continue;
        }
        let scaling = policy.node_slots(&node.node_id, Some(ram), Some(cpu), allow_scale_up, true);
        if scaling.gated {
            continue;
        }
        eligible.push((node, scaling.effective_slots, node_disk));
    }
    let all_disk_probed = eligible
        .iter()
        .all(|(_, _, d)| matches!(d, NodeDiskTelemetry::Probed { .. }));
    let mut by_id = BTreeMap::new();
    let mut drfh_hosts = Vec::with_capacity(eligible.len());
    for (node, effective_slots, node_disk) in eligible {
        let disk_probed = matches!(node_disk, NodeDiskTelemetry::Probed { .. });
        let disk_pair = match (all_disk_probed, node_disk) {
            (true, NodeDiskTelemetry::Probed { usable_gb }) => (
                (REFERENCE_DISK_HEADROOM_GB - usable_gb).max(0.0),
                REFERENCE_DISK_HEADROOM_GB,
            ),
            (_, NodeDiskTelemetry::Gated) => continue,
            _ => (0.0, 1.0),
        };
        if let Some(host) = policy.drfh_host(node, effective_slots, disk_pair) {
            by_id.insert(node.node_id.as_str(), (node, disk_probed));
            drfh_hosts.push(host);
        }
    }
    let choices = rank_hosts(
        &drfh_hosts,
        &demand.demand_vec(),
        Some(&demand.affinity_vec()),
        None,
    );
    let mut scored: Vec<_> = choices
        .into_iter()
        .filter_map(|choice| {
            let (node, disk_probed) = *by_id.get(choice.host_id.as_str())?;
            let secondary = if demand.is_zero_heavy() {
                choice.active_bottleneck
            } else {
                choice.pre_dominant_score
            };
            let base = 0.5
                * (choice.weighted_chebyshev + (secondary / node.weight))
                * PERCENT_SCALE;
            let derp = derp_penalty(derp_peers.get(&node.node_id).copied().unwrap_or(false));
            let score = base
                + policy.anti_pin_spread_penalty * f64::from(node.recent_dispatches)
                + derp;
            score
                .is_finite()
                .then_some((node, score, choice.cosine_affinity, disk_probed))
        })
        .collect();
    let sort_key = |(_, score, cos, disk_probed): &(&NodeCapacitySample, f64, f64, bool)| {
        (
            score_order_key(*score),
            Reverse(score_order_key(*cos)),
            Reverse(*disk_probed),
        )
    };
    scored.sort_by(|a, b| sort_key(a).cmp(&sort_key(b)).then_with(|| a.0.node_id.cmp(&b.0.node_id)));
    let mut selected: Vec<_> = scored.into_iter().map(|(n, s, _, _)| (n, s)).collect();
    if derp_peers.len() >= 2 && selected.len() >= 2 {
        let draw = getrandom::u64().unwrap_or_default();
        let history = LATENCIES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        choose_peer(&mut selected, derp_peers, &history, Instant::now(), draw);
    }
    selected
}

pub(super) fn decision(ranked: &[(&NodeCapacitySample, f64)], checked: usize) -> BalanceDecision {
    match ranked.first().copied() {
        Some((node, score)) => BalanceDecision::Selected {
            node_id: node.node_id.clone(),
            score,
            reason: if node.node_id != "local"
                && ranked.iter().skip(1).any(|(_, other)| *other < score)
            {
                "peer_power_of_two"
            } else {
                "lowest_weighted_load"
            },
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

    pub(super) fn reset(&mut self, name: &str) {
        self.entries.remove(name);
    }

    pub(crate) fn record_success(&mut self, name: &str) {
        finish_probe(name);
        self.entries.remove(name);
    }

    pub(crate) fn record_failure(&mut self, name: &str, now: Instant) -> Duration {
        EXCHANGE_START.take();
        forget_latency(name);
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

    fn pick<'a>(
        nodes: &'a [NodeCapacitySample],
        mesh: &BTreeMap<String, bool>,
        history: &History,
        now: Instant,
        draw: u64,
    ) -> &'a str {
        let mut ranked: Vec<_> = nodes
            .iter()
            .map(|node| (node, derp_penalty(mesh[&node.node_id])))
            .collect();
        ranked.sort_by(|a, b| a.1.total_cmp(&b.1));
        choose_peer(&mut ranked, mesh, history, now, draw);
        &ranked[0].0.node_id
    }

    #[test]
    fn only_matching_successful_capacity_probes_update_live_routing() {
        let fast = "fast-probe.test.ts.net";
        let slow = "slow-probe.test.ts.net";
        let nodes = [sample(slow, 5.0, 5.0), sample(fast, 15.0, 15.0)];
        let mesh = BTreeMap::from([(fast.to_owned(), false), (slow.to_owned(), false)]);
        let select = || {
            ranked_nodes_with_derp(
                &BalancePolicy::default(),
                &nodes,
                &[],
                true,
                &mesh,
                PlacementDemand::HeavyBuild,
                NodeDiskTelemetry::Unknown,
            )[0]
            .0
        };
        let mut tracker = PeerBackoffTracker::default();
        assert_eq!(select().node_id, slow);
        let _ = TailscalePeersBackend::is_peer_derp_relayed(fast);
        tracker.record_failure(fast, Instant::now());
        assert!(EXCHANGE_START.take().is_none());
        let _ = TailscalePeersBackend::is_peer_derp_relayed(slow);
        tracker.record_success(fast);
        assert!(!LATENCIES.lock().unwrap().contains_key(fast));
        for (id, ms) in [(slow, 200), (fast, 15)] {
            let _ = TailscalePeersBackend::is_peer_derp_relayed(id);
            let (key, start) = EXCHANGE_START.take().unwrap();
            EXCHANGE_START.set(Some((key, start - Duration::from_millis(ms))));
            tracker.record_success(id);
        }
        assert_eq!(select().node_id, fast);
    }

    #[test]
    fn idle_remote_beats_busy_local_with_consistent_policy_score() {
        let now = Instant::now();
        let idle = sample("idle", 3.0, 3.0);
        let local = sample("local", 60.0, 60.0);
        let busy = sample("busy", 75.0, 75.0);
        let mesh = BTreeMap::from([("idle".into(), false), ("busy".into(), false)]);
        let mut history = History::new();
        observe(&mut history, "idle", Duration::from_secs(1), now);
        observe(&mut history, "busy", Duration::from_millis(1), now);
        let mut ranked = vec![(&idle, 2.0), (&local, 40.0)];
        choose_peer(&mut ranked, &mesh, &history, now, 0);
        let single = decision(&ranked, 2);
        assert_eq!(single, BalanceDecision::Selected {
            node_id: "idle".into(), score: 2.0, reason: "lowest_weighted_load",
        });
        ranked.push((&busy, 50.0));
        choose_peer(&mut ranked, &mesh, &history, now, 0);
        assert_eq!(decision(&ranked, 3), single);
        assert_eq!(ranked[2].1, 50.0);
    }

    #[test]
    fn faster_peer_winning_above_minimum_reports_policy_load_and_p2c_reason() {
        let now = Instant::now();
        let slow = sample("slow", 3.0, 3.0);
        let fast = sample("fast", 9.0, 9.0);
        let local = sample("local", 12.0, 12.0);
        let mesh = BTreeMap::from([("slow".into(), false), ("fast".into(), false)]);
        let mut history = History::new();
        observe(&mut history, "slow", Duration::from_millis(80), now);
        observe(&mut history, "fast", Duration::from_millis(10), now);
        let mut ranked = [(&slow, 2.0), (&fast, 6.0), (&local, 8.0)];
        choose_peer(&mut ranked, &mesh, &history, now, 1);
        assert_eq!(decision(&ranked, 3), BalanceDecision::Selected {
            node_id: "fast".into(), score: 6.0, reason: "peer_power_of_two",
        });
    }

    #[test]
    fn p2c_prefers_direct_but_a_fast_relay_can_win() {
        let now = Instant::now();
        let nodes = [sample("direct", 10.0, 10.0), sample("relay", 10.0, 10.0)];
        let mesh = BTreeMap::from([("direct".into(), false), ("relay".into(), true)]);
        let mut history = History::new();
        observe(&mut history, "direct", Duration::from_millis(30), now);
        observe(&mut history, "relay", Duration::from_millis(20), now);
        assert_eq!(pick(&nodes, &mesh, &history, now, 1), "direct");
        observe(&mut history, "direct", Duration::from_millis(90), now);
        assert_eq!(pick(&nodes, &mesh, &history, now, 0), "relay");
    }

    #[test]
    fn p2c_spike_is_immediate_and_recovery_is_exponential() {
        let now = Instant::now();
        let nodes = [sample("a", 10.0, 10.0), sample("b", 10.0, 10.0)];
        let mesh = BTreeMap::from([("a".into(), false), ("b".into(), false)]);
        let mut history = History::new();
        observe(&mut history, "a", Duration::from_millis(10), now);
        observe(&mut history, "b", Duration::from_millis(50), now);
        assert_eq!(pick(&nodes, &mesh, &history, now, 0), "a");
        observe(&mut history, "a", Duration::from_millis(210), now);
        assert_eq!(pick(&nodes, &mesh, &history, now, 0), "b");
        observe(&mut history, "a", Duration::from_millis(10), now + DECAY);
        assert!((history["a"].peak_ms - (10.0 + 200.0 / std::f64::consts::E)).abs() < 1e-6);
        assert_eq!(pick(&nodes, &mesh, &history, now + DECAY, 1), "b");
        assert_eq!(pick(&nodes, &mesh, &history, now + DECAY * 2, 0), "a");
        assert!(history["b"].estimate(now + MAX_AGE).is_none());
    }

    #[test]
    fn p2c_inflight_pressure_and_distinct_pair_sampling() {
        let now = Instant::now();
        let mut nodes = [
            sample("a", 10.0, 10.0),
            sample("b", 10.0, 10.0),
            sample("c", 10.0, 10.0),
        ];
        let mut history = History::new();
        let mut mesh = BTreeMap::new();
        for (id, ms) in [("a", 10), ("b", 25), ("c", 60)] {
            mesh.insert(id.to_owned(), false);
            observe(&mut history, id, Duration::from_millis(ms), now);
        }
        assert_eq!(pick(&nodes, &mesh, &history, now, 0), "a");
        nodes[0].active_heavy_jobs = 2;
        assert_eq!(pick(&nodes, &mesh, &history, now, 0), "b");
        nodes[0].active_heavy_jobs = 0;
        // Draw b and c. Faster a cannot win outside the pair.
        assert_eq!(pick(&nodes, &mesh, &history, now, (1 << 32) | 1), "b");
        history.remove("b");
        assert_eq!(pick(&nodes, &mesh, &history, now, 1), "a");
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
        let ranked = ranked_nodes_with_derp(
            &policy,
            &equal,
            &[],
            true,
            &derp,
            PlacementDemand::HeavyBuild,
            NodeDiskTelemetry::Unknown,
        );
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
        let ranked_spill = ranked_nodes_with_derp(
            &policy,
            &overloaded,
            &[],
            true,
            &derp,
            PlacementDemand::HeavyBuild,
            NodeDiskTelemetry::Unknown,
        );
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

    #[test]
    fn drfh_score_ranks_lighter_peer_first_and_probed_disk_breaks_ties() {
        let policy = BalancePolicy::default();
        let derp_two_peers = BTreeMap::from([
            ("a-peer.net.ts.net".into(), false),
            ("b-peer.net.ts.net".into(), false),
        ]);

        // (a) A significantly lighter peer (10% CPU/RAM) wins over a busier probed-disk local host (80% CPU/RAM).
        let busier_local = [
            sample("a-peer.net.ts.net", 10.0, 10.0),
            sample("b-peer.net.ts.net", 12.0, 12.0),
            sample("local", 80.0, 80.0),
        ];
        for demand in [PlacementDemand::HeavyBuild, PlacementDemand::ZeroHeavyReview] {
            let ranked = ranked_nodes_with_derp(
                &policy,
                &busier_local,
                &[],
                true,
                &BTreeMap::new(),
                demand,
                NodeDiskTelemetry::Probed { usable_gb: 40.0 },
            );
            assert_eq!(ranked[0].0.node_id, "a-peer.net.ts.net", "{demand:?}");
            assert_eq!(ranked[2].0.node_id, "local", "{demand:?}");

            let p2c_ranked = ranked_nodes_with_derp(
                &policy,
                &busier_local,
                &[],
                true,
                &derp_two_peers,
                demand,
                NodeDiskTelemetry::Probed { usable_gb: 40.0 },
            );
            assert_ne!(p2c_ranked[0].0.node_id, "local", "{demand:?} P2C must pick lighter peer");
        }

        // (b) On equal/tied load score, probed local disk breaks the tie over unknown-disk peers
        // (even though "a-peer" and "b-peer" sort alphabetically ahead of "local").
        let tied_nodes = [
            sample("a-peer.net.ts.net", 20.0, 20.0),
            sample("b-peer.net.ts.net", 20.0, 20.0),
            sample("local", 20.0, 20.0),
        ];
        for demand in [PlacementDemand::HeavyBuild, PlacementDemand::ZeroHeavyReview] {
            for derp in [&BTreeMap::new(), &derp_two_peers] {
                let ranked = ranked_nodes_with_derp(
                    &policy,
                    &tied_nodes,
                    &[],
                    true,
                    derp,
                    demand,
                    NodeDiskTelemetry::Probed { usable_gb: 40.0 },
                );
                assert_eq!(ranked[0].0.node_id, "local", "{demand:?}, derp={derp:?}");
                assert!(matches!(
                    decision(&ranked, tied_nodes.len()),
                    BalanceDecision::Selected {
                        ref node_id,
                        reason: "lowest_weighted_load",
                        ..
                    } if node_id == "local"
                ));
            }

            // When local disk fails its floor (`Gated`), local fails closed and spills to the peer.
            let gated = ranked_nodes_with_derp(
                &policy,
                &tied_nodes,
                &[],
                true,
                &BTreeMap::new(),
                demand,
                NodeDiskTelemetry::Gated,
            );
            assert!(gated.iter().all(|(n, _)| n.node_id != "local"));
            assert_eq!(gated[0].0.node_id, "a-peer.net.ts.net");
        }
    }
}
