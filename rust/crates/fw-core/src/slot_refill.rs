//! Deterministic slot refill planning for Fleet Watch dispatchers.
#![forbid(unsafe_code)]

use crate::elastic_pools::{ProjectPool, valid_pools};
use crate::host_guards::{HostGuard, valid_guards};
use crate::resource_scaling::{
    DEFAULT_MAX_CPU_PCT, MAX_SCALED_HEAVY_JOBS, ResourceScalingInput, ResourceScalingResult,
    combine_hard_caps, scale_slots, valid_gate_pct,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;

pub const MAX_ENGINE_COUNT: u32 = 100_000;
/// Streams a burn-mode provider may fill before any headroom bonus.
pub const DEFAULT_BURN_MODE_FLOOR_STREAMS: usize = 2;
const REFILL_RAM_PCT: std::ops::RangeInclusive<u8> = 10..=95;
const DEFAULT_MAX_RAM_PCT: f64 = 90.0;
const FULL_RAM_PCT: f64 = 100.0;

fn default_true() -> bool {
    true
}

/// Shared wire format for the engine toggle store and the standalone hook.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SlotRefill {
    pub enabled: bool,
    pub min_active_streams: NonZeroU32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_active_streams: Option<NonZeroU32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_ram_pct: Option<u8>,
    /// Streams for a burn-mode provider. None keeps config.json's `burn_mode_floor` or the default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub burn_min_streams: Option<NonZeroU32>,
    /// Per-project budgets. A patch without this field keeps the saved pools.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_pools: Option<Vec<ProjectPool>>,
    /// CPU and RAM limits by host. A patch without this field keeps the saved guards.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_guards: Option<Vec<HostGuard>>,
}

impl Default for SlotRefill {
    fn default() -> Self {
        Self {
            enabled: false,
            min_active_streams: NonZeroU32::MIN,
            max_active_streams: None,
            max_ram_pct: None,
            burn_min_streams: None,
            project_pools: None,
            host_guards: None,
        }
    }
}

impl SlotRefill {
    pub fn valid(&self) -> bool {
        self.min_active_streams.get() <= MAX_ENGINE_COUNT
            && self
                .max_active_streams
                .is_none_or(|max| max >= self.min_active_streams && max.get() <= MAX_ENGINE_COUNT)
            && self
                .max_ram_pct
                .is_none_or(|pct| REFILL_RAM_PCT.contains(&pct))
            && self.burn_min_streams.is_none_or(|burn| {
                burn.get() <= MAX_ENGINE_COUNT
                    && self.max_active_streams.is_none_or(|max| burn <= max)
            })
            && valid_pools(self.pools())
            && valid_guards(self.guards())
    }

    pub fn pools(&self) -> &[ProjectPool] {
        self.project_pools.as_deref().unwrap_or_default()
    }

    pub fn apply_to(&self, policy: &mut SlotRefillPolicy) {
        policy.enabled = self.enabled && self.valid();
        policy.target_slots_per_pool = self.min_active_streams.get() as usize;
        policy.max_active_streams = self.max_active_streams.map(|n| n.get() as usize);
        policy.elastic = !self.pools().is_empty();
        if let Some(pct) = self.max_ram_pct {
            policy.max_ram_pct = pct.into();
        }
        if let Some(burn) = self.burn_min_streams {
            policy.burn_mode_floor = burn.get() as usize;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SlotRefillPolicy {
    pub enabled: bool,
    /// Normal target for each pool, counting local and remote work together.
    pub target_slots_per_pool: usize,
    /// Minimum target for pools whose provider is in burn mode.
    pub burn_mode_floor: usize,
    /// Aggregate ceiling across all pools, including burn-mode starts.
    pub max_active_streams: Option<usize>,
    pub max_ram_pct: f64,
    /// Optional host CPU ceiling percentage (`(0.0..=100.0]`); defaults to `DEFAULT_MAX_CPU_PCT`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cpu_pct: Option<f64>,
    /// Whether abundant RAM/CPU headroom may scale effective slots above the base target.
    #[serde(default = "default_true")]
    pub dynamic_scaling_enabled: bool,
    pub max_heavy_local: usize,
    /// Open PR ceiling for automatic slot refill, populated from `engine_settings.limits.max_open_prs` when finite.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_open_prs: Option<u32>,
    /// Total worker slots by eligible offload host.
    pub remote_hosts: BTreeMap<String, usize>,
    /// Project budgets are active, so the target may stretch to `max_active_streams`.
    #[serde(skip)]
    pub elastic: bool,
    /// Hold new starts while CPU is unknown. Set by an explicit CPU guard.
    #[serde(skip)]
    pub require_known_cpu: bool,
}

impl Default for SlotRefillPolicy {
    fn default() -> Self {
        Self {
            enabled: false,
            target_slots_per_pool: 1,
            burn_mode_floor: DEFAULT_BURN_MODE_FLOOR_STREAMS,
            max_active_streams: None,
            max_ram_pct: DEFAULT_MAX_RAM_PCT,
            max_cpu_pct: None,
            dynamic_scaling_enabled: true,
            max_heavy_local: 2,
            max_open_prs: None,
            remote_hosts: BTreeMap::new(),
            elastic: false,
            require_known_cpu: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderGateDecision {
    Allow,
    /// Defer new starts while the provider reduces concurrency.
    StepDown,
    Hold,
}

/// Occupancy and admission data from one scheduling observation.
///
/// The caller must omit unknown or stale pool counts, host counts and gate
/// decisions, and supply None for unknown or stale RAM. Idle pools and hosts
/// have an explicit zero count. Active conflict keys must cover every host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SlotSnapshot {
    pub active_slots_per_pool: BTreeMap<String, usize>,
    pub active_slots_per_host: BTreeMap<String, usize>,
    pub current_ram_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_cpu_pct: Option<f64>,
    pub active_heavy_local: usize,
    pub provider_gates: BTreeMap<String, ProviderGateDecision>,
    /// Providers that get the burn floor. Quota caps do not read this.
    pub burn_mode_providers: BTreeSet<String>,
    /// Providers limited to one worker, started only while every pool is idle.
    #[serde(default)]
    pub serial_providers: BTreeSet<String>,
    pub active_conflict_keys: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_prs_count: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefillCandidate {
    pub task_id: String,
    /// Higher values are selected first.
    pub priority: i32,
    pub required_pool: String,
    pub provider: String,
    pub is_heavy_local: bool,
    pub remote_eligible: bool,
    /// A canonical file or worktree key shared with the active snapshot.
    /// None means the task declares no exclusive resource.
    pub conflict_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefillPlacement {
    Local,
    Remote { host: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefillAssignment {
    pub task_id: String,
    pub pool: String,
    pub placement: RefillPlacement,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefillPlan {
    pub assignments: Vec<RefillAssignment>,
}

impl SlotRefillPolicy {
    #[must_use]
    pub fn effective_max_cpu_pct(&self) -> f64 {
        self.max_cpu_pct.unwrap_or(DEFAULT_MAX_CPU_PCT)
    }

    pub fn allows_ram(&self, current_pct: Option<f64>) -> bool {
        (0.0..=FULL_RAM_PCT).contains(&self.max_ram_pct)
            && current_pct.is_some_and(|pct| (0.0..self.max_ram_pct).contains(&pct))
    }

    pub fn allows_cpu(&self, current_pct: Option<f64>) -> bool {
        let max_cpu = self.effective_max_cpu_pct();
        valid_gate_pct(max_cpu)
            && current_pct.map_or(!self.require_known_cpu, |pct| (0.0..max_cpu).contains(&pct))
    }

    /// Compute effective target slots for a pool from live host RAM/CPU headroom.
    #[must_use]
    pub fn effective_target_slots(
        &self,
        burn_mode: bool,
        current_ram_pct: Option<f64>,
        current_cpu_pct: Option<f64>,
        extra_hard_cap: Option<usize>,
    ) -> ResourceScalingResult {
        let base_target = if burn_mode {
            self.target_slots_per_pool.max(self.burn_mode_floor)
        } else {
            self.target_slots_per_pool
        };
        let base_target = match self.max_active_streams {
            Some(max) if self.elastic => base_target.max(max),
            _ => base_target,
        };
        scale_slots(ResourceScalingInput {
            base_slots: base_target,
            min_step_down_floor: 1,
            hard_cap: combine_hard_caps(self.max_active_streams, extra_hard_cap),
            ram_pct: current_ram_pct,
            max_ram_pct: self.max_ram_pct,
            cpu_pct: current_cpu_pct,
            max_cpu_pct: self.effective_max_cpu_pct(),
            allow_scale_up: self.dynamic_scaling_enabled,
            require_known_ram: true,
            require_known_cpu: self.require_known_cpu,
        })
    }

    /// Compute effective local heavy job capacity from live host RAM/CPU headroom.
    #[must_use]
    pub fn effective_max_heavy_local(
        &self,
        current_ram_pct: Option<f64>,
        current_cpu_pct: Option<f64>,
    ) -> ResourceScalingResult {
        scale_slots(ResourceScalingInput {
            base_slots: self.max_heavy_local,
            min_step_down_floor: 1,
            hard_cap: combine_hard_caps(
                self.max_active_streams,
                Some(self.max_heavy_local.max(MAX_SCALED_HEAVY_JOBS)),
            ),
            ram_pct: current_ram_pct,
            max_ram_pct: self.max_ram_pct,
            cpu_pct: current_cpu_pct,
            max_cpu_pct: self.effective_max_cpu_pct(),
            allow_scale_up: self.dynamic_scaling_enabled,
            require_known_ram: true,
            require_known_cpu: self.require_known_cpu,
        })
    }
}

/// Plan queued starts by descending priority, then ascending task ID.
/// Tied duplicate entries are considered in input order. Remote hosts are
/// considered by ascending ID when a heavy job cannot fit locally.
///
/// Candidates for the same pool must name its configured provider.
/// The dispatcher must revalidate or reserve against the same snapshot before
/// launching work. Planning changes only this batch's projected occupancy.
pub fn plan_refills(
    policy: &SlotRefillPolicy,
    snapshot: &SlotSnapshot,
    candidates: &[RefillCandidate],
) -> RefillPlan {
    let mut plan = RefillPlan::default();
    if !policy.enabled
        || !policy.allows_ram(snapshot.current_ram_pct)
        || !policy.allows_cpu(snapshot.current_cpu_pct)
    {
        return plan;
    }
    if let Some(limit) = policy.max_open_prs
        && snapshot.open_prs_count.is_none_or(|open| open >= limit)
    {
        return plan;
    }

    let remaining = policy.max_active_streams.map_or(usize::MAX, |cap| {
        snapshot
            .active_slots_per_pool
            .values()
            .copied()
            .fold(cap, usize::saturating_sub)
    });
    let mut queued: Vec<_> = candidates.iter().collect();
    queued.sort_by_key(|candidate| (std::cmp::Reverse(candidate.priority), &candidate.task_id));
    let mut pools = snapshot.active_slots_per_pool.clone();
    let mut hosts = snapshot.active_slots_per_host.clone();
    let mut conflicts: BTreeSet<&str> = snapshot
        .active_conflict_keys
        .iter()
        .map(String::as_str)
        .collect();
    let mut selected = BTreeSet::new();
    let mut heavy_local = snapshot.active_heavy_local;

    for candidate in queued {
        if plan.assignments.len() >= remaining {
            break;
        }
        if candidate.task_id.is_empty()
            || selected.contains(candidate.task_id.as_str())
            || snapshot.provider_gates.get(&candidate.provider)
                != Some(&ProviderGateDecision::Allow)
            || candidate
                .conflict_key
                .as_deref()
                .is_some_and(|key| key.is_empty() || conflicts.contains(key))
        {
            continue;
        }

        // Planned starts are already in `pools`, so a serial provider also waits for this batch.
        if snapshot.serial_providers.contains(&candidate.provider)
            && pools.values().any(|slots| *slots > 0)
        {
            continue;
        }
        let Some(pool_slots) = pools.get_mut(&candidate.required_pool) else {
            continue;
        };
        let burn_mode = snapshot.burn_mode_providers.contains(&candidate.provider);
        let target = policy
            .effective_target_slots(
                burn_mode,
                snapshot.current_ram_pct,
                snapshot.current_cpu_pct,
                None,
            )
            .effective_slots;
        if *pool_slots >= target {
            continue;
        }

        let effective_heavy_local = policy
            .effective_max_heavy_local(snapshot.current_ram_pct, snapshot.current_cpu_pct)
            .effective_slots;
        let placement = if !candidate.is_heavy_local {
            RefillPlacement::Local
        } else if heavy_local < effective_heavy_local {
            heavy_local += 1;
            RefillPlacement::Local
        } else if candidate.remote_eligible {
            let Some((host, slots)) = hosts.iter_mut().find(|(host, slots)| {
                policy
                    .remote_hosts
                    .get(host.as_str())
                    .is_some_and(|capacity| **slots < *capacity)
            }) else {
                continue;
            };
            *slots += 1;
            RefillPlacement::Remote { host: host.clone() }
        } else {
            continue;
        };

        *pool_slots += 1;
        selected.insert(candidate.task_id.as_str());
        if let Some(key) = candidate.conflict_key.as_deref() {
            conflicts.insert(key);
        }
        plan.assignments.push(RefillAssignment {
            task_id: candidate.task_id.clone(),
            pool: candidate.required_pool.clone(),
            placement,
        });
    }

    plan
}

#[cfg(test)]
#[path = "slot_refill_burn_tests.rs"]
mod burn_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> SlotRefillPolicy {
        SlotRefillPolicy {
            enabled: true,
            ..SlotRefillPolicy::default()
        }
    }

    fn snapshot() -> SlotSnapshot {
        SlotSnapshot {
            active_slots_per_pool: BTreeMap::from([("writers".into(), 0), ("reviewers".into(), 0)]),
            active_slots_per_host: BTreeMap::new(),
            current_ram_pct: Some(50.0),
            current_cpu_pct: None,
            active_heavy_local: 0,
            provider_gates: BTreeMap::from([("codex".into(), ProviderGateDecision::Allow)]),
            burn_mode_providers: BTreeSet::new(),
            serial_providers: BTreeSet::new(),
            active_conflict_keys: BTreeSet::new(),
            open_prs_count: None,
        }
    }

    fn candidate(task_id: &str, priority: i32) -> RefillCandidate {
        RefillCandidate {
            task_id: task_id.into(),
            priority,
            required_pool: "writers".into(),
            provider: "codex".into(),
            is_heavy_local: false,
            remote_eligible: false,
            conflict_key: None,
        }
    }

    fn task_ids(plan: &RefillPlan) -> Vec<&str> {
        plan.assignments
            .iter()
            .map(|assignment| assignment.task_id.as_str())
            .collect()
    }

    #[test]
    fn policy_is_opt_in_with_safe_serde_defaults() {
        let default: SlotRefillPolicy = serde_json::from_str("{}").unwrap();
        assert_eq!(default, SlotRefillPolicy::default());
        assert!(!default.enabled);
        assert_eq!(default.max_ram_pct, 90.0);
        assert_eq!(default.max_heavy_local, 2);
        assert!(
            plan_refills(&default, &snapshot(), &[candidate("ready", 1)])
                .assignments
                .is_empty()
        );
    }

    #[test]
    fn burn_mode_refills_a_completed_slot_up_to_the_floor() {
        let policy = SlotRefillPolicy {
            burn_mode_floor: 3,
            ..policy()
        };
        let mut snapshot = snapshot();
        let queue = [candidate("next", 2), candidate("later", 1)];
        snapshot.burn_mode_providers.insert("codex".into());
        snapshot.active_slots_per_pool.insert("writers".into(), 3);
        assert!(
            plan_refills(&policy, &snapshot, &queue)
                .assignments
                .is_empty()
        );

        snapshot.active_slots_per_pool.insert("writers".into(), 2);
        assert_eq!(
            task_ids(&plan_refills(&policy, &snapshot, &queue)),
            ["next"]
        );

        snapshot.burn_mode_providers.clear();
        assert!(
            plan_refills(&policy, &snapshot, &queue)
                .assignments
                .is_empty()
        );
    }

    #[test]
    fn burn_floor_cannot_lower_the_normal_target() {
        let policy = SlotRefillPolicy {
            target_slots_per_pool: 2,
            burn_mode_floor: 1,
            ..policy()
        };
        let mut snapshot = snapshot();
        snapshot.burn_mode_providers.insert("codex".into());
        let queue = [candidate("b", 1), candidate("a", 1), candidate("c", 1)];
        assert_eq!(
            task_ids(&plan_refills(&policy, &snapshot, &queue)),
            ["a", "b"]
        );
    }

    #[test]
    fn global_ceiling_reserves_across_pools_even_in_burn_mode() {
        let mut policy = policy();
        policy.max_active_streams = Some(3);
        policy.burn_mode_floor = 5;
        let mut snapshot = snapshot();
        snapshot.active_slots_per_pool.insert("writers".into(), 2);
        let first = candidate("first", 2);
        snapshot.burn_mode_providers.insert(first.provider.clone());
        let mut second = candidate("second", 1);
        second.required_pool = "reviewers".into();
        let queue = [second, first];
        assert_eq!(
            task_ids(&plan_refills(&policy, &snapshot, &queue)),
            ["first"]
        );
        snapshot.active_slots_per_pool.insert("reviewers".into(), 1);
        assert!(
            plan_refills(&policy, &snapshot, &queue)
                .assignments
                .is_empty()
        );
    }

    #[test]
    fn ram_gate_fails_closed_for_all_placements() {
        let mut policy = policy();
        policy.remote_hosts.insert("offload".into(), 1);
        let mut snapshot = snapshot();
        snapshot.active_heavy_local = policy.max_heavy_local;
        snapshot.active_slots_per_host.insert("offload".into(), 0);
        let mut heavy = candidate("heavy", 2);
        heavy.is_heavy_local = true;
        heavy.remote_eligible = true;
        let queue = [heavy, candidate("light", 1)];
        for ram in [
            None,
            Some(f64::NAN),
            Some(f64::INFINITY),
            Some(-1.0),
            Some(policy.max_ram_pct),
            Some(90.1),
        ] {
            snapshot.current_ram_pct = ram;
            assert!(
                plan_refills(&policy, &snapshot, &queue)
                    .assignments
                    .is_empty()
            );
        }
        snapshot.current_ram_pct = Some(89.9);
        assert_eq!(
            task_ids(&plan_refills(&policy, &snapshot, &queue)),
            ["heavy"]
        );
        policy.max_ram_pct = f64::NAN;
        assert!(
            plan_refills(&policy, &snapshot, &queue)
                .assignments
                .is_empty()
        );
    }

    #[test]
    fn heavy_work_fills_local_then_offloads_within_known_host_capacity() {
        let policy = SlotRefillPolicy {
            target_slots_per_pool: 5,
            remote_hosts: BTreeMap::from([
                ("a-unknown".into(), 3),
                ("b-full".into(), 1),
                ("c-offload".into(), 2),
                ("d-offload".into(), 1),
            ]),
            ..policy()
        };
        let mut snapshot = snapshot();
        snapshot.active_heavy_local = 1;
        snapshot.active_slots_per_host = BTreeMap::from([
            ("b-full".into(), 1),
            ("c-offload".into(), 1),
            ("d-offload".into(), 0),
        ]);
        let mut queue: Vec<_> = ["local", "ineligible", "remote1", "remote2", "overflow"]
            .into_iter()
            .enumerate()
            .map(|(index, id)| {
                let mut job = candidate(id, 5 - index as i32);
                job.is_heavy_local = true;
                job.remote_eligible = id != "ineligible";
                job
            })
            .collect();
        queue.push(candidate("light", 0));
        let plan = plan_refills(&policy, &snapshot, &queue);
        assert_eq!(task_ids(&plan), ["local", "remote1", "remote2", "light"]);
        assert_eq!(
            plan.assignments
                .into_iter()
                .map(|entry| entry.placement)
                .collect::<Vec<_>>(),
            [
                RefillPlacement::Local,
                RefillPlacement::Remote {
                    host: "c-offload".into()
                },
                RefillPlacement::Remote {
                    host: "d-offload".into()
                },
                RefillPlacement::Local,
            ]
        );
    }

    #[test]
    fn held_stepped_down_and_unknown_providers_cannot_claim_slots() {
        let mut snapshot = snapshot();
        snapshot
            .provider_gates
            .insert("held".into(), ProviderGateDecision::Hold);
        snapshot
            .provider_gates
            .insert("paced".into(), ProviderGateDecision::StepDown);
        let mut queue = vec![candidate("allowed", 0)];
        for provider in ["held", "paced", "unknown"] {
            let mut job = candidate(provider, 1);
            job.provider = provider.into();
            queue.push(job);
        }
        assert_eq!(
            task_ids(&plan_refills(&policy(), &snapshot, &queue)),
            ["allowed"]
        );
    }

    #[test]
    fn conflicts_apply_to_active_work_and_across_pools_in_the_plan() {
        let mut snapshot = snapshot();
        snapshot.active_conflict_keys.insert("in-use".into());
        let mut active = candidate("active-conflict", 3);
        active.conflict_key = Some("in-use".into());
        let mut first = candidate("a-first", 2);
        first.conflict_key = Some("shared-tree".into());
        let mut collision = candidate("b-collision", 2);
        collision.conflict_key = first.conflict_key.clone();
        collision.required_pool = "reviewers".into();
        let mut independent = candidate("independent", 1);
        independent.required_pool = "reviewers".into();
        let queue = [collision, independent, first, active];
        let plan = plan_refills(&policy(), &snapshot, &queue);
        assert_eq!(task_ids(&plan), ["a-first", "independent"]);
        assert_eq!(
            plan,
            plan_refills(
                &policy(),
                &snapshot,
                &queue.into_iter().rev().collect::<Vec<_>>()
            )
        );
    }

    #[test]
    fn missing_pool_occupancy_is_not_an_idle_pool_and_ids_are_reserved_once() {
        let policy = SlotRefillPolicy {
            target_slots_per_pool: 3,
            ..policy()
        };
        let mut unknown = candidate("unknown-pool", 3);
        unknown.required_pool = "unobserved".into();
        let queue = [
            unknown,
            candidate("duplicate", 2),
            candidate("duplicate", 1),
        ];
        assert_eq!(
            task_ids(&plan_refills(&policy, &snapshot(), &queue)),
            ["duplicate"]
        );
    }

    #[test]
    fn open_prs_cap_blocks_refills_when_at_or_above_limit() {
        let mut policy = policy();
        policy.max_open_prs = Some(5);
        let queue = [candidate("ready", 1)];
        let mut snapshot = snapshot();

        snapshot.open_prs_count = Some(4);
        assert_eq!(task_ids(&plan_refills(&policy, &snapshot, &queue)), ["ready"]);

        for open in [5, 6] {
            snapshot.open_prs_count = Some(open);
            assert!(
                plan_refills(&policy, &snapshot, &queue)
                    .assignments
                    .is_empty(),
                "expected refill blocked at open_prs_count={open}"
            );
        }

        policy.max_open_prs = None;
        snapshot.open_prs_count = Some(100);
        assert_eq!(task_ids(&plan_refills(&policy, &snapshot, &queue)), ["ready"]);
    }

    #[test]
    fn open_prs_cap_fails_closed_when_count_is_unknown() {
        let mut policy = policy();
        policy.max_open_prs = Some(30);
        let queue = [candidate("ready", 1)];
        let mut snapshot = snapshot();
        snapshot.open_prs_count = None;
        assert!(
            plan_refills(&policy, &snapshot, &queue)
                .assignments
                .is_empty(),
            "expected refill blocked when max_open_prs is set and open_prs_count is unknown"
        );
    }

    #[test]
    fn dynamic_resource_scaling_expands_on_headroom_steps_down_and_respects_caps() {
        let mut policy = SlotRefillPolicy {
            target_slots_per_pool: 2,
            max_ram_pct: 90.0,
            max_cpu_pct: Some(85.0),
            max_heavy_local: 2,
            ..policy()
        };
        let queue: Vec<_> = ["a", "b", "c", "d", "e"]
            .into_iter()
            .map(|id| {
                let mut job = candidate(id, 1);
                job.is_heavy_local = true;
                job
            })
            .collect();

        // Low load (RAM 55.8%, CPU 25%): scales 2 -> 3 slots and 2 -> 3 heavy local
        let mut snap = snapshot();
        snap.current_ram_pct = Some(55.8);
        snap.current_cpu_pct = Some(25.0);
        assert_eq!(task_ids(&plan_refills(&policy, &snap, &queue)), ["a", "b", "c"]);

        // Very low load (RAM 40%, CPU 20%): scales 2 -> 4 slots
        snap.current_ram_pct = Some(40.0);
        snap.current_cpu_pct = Some(20.0);
        assert_eq!(task_ids(&plan_refills(&policy, &snap, &queue)), ["a", "b", "c", "d"]);

        // Hard cap clamps dynamic scale-up
        policy.max_active_streams = Some(3);
        assert_eq!(task_ids(&plan_refills(&policy, &snap, &queue)), ["a", "b", "c"]);
        policy.max_active_streams = None;

        // Unknown CPU fails closed (no scale-up above base 2)
        snap.current_cpu_pct = None;
        assert_eq!(task_ids(&plan_refills(&policy, &snap, &queue)), ["a", "b"]);

        // High RAM pressure (85% vs 90%) steps down 2 -> 1 even when CPU is low
        snap.current_ram_pct = Some(85.0);
        snap.current_cpu_pct = Some(20.0);
        assert_eq!(task_ids(&plan_refills(&policy, &snap, &queue)), ["a"]);

        // CPU at or above max_cpu_pct blocks all refills
        snap.current_ram_pct = Some(30.0);
        snap.current_cpu_pct = Some(85.0);
        assert!(plan_refills(&policy, &snap, &queue).assignments.is_empty());

        // Disabling dynamic scaling holds at base 2 even at low load
        policy.dynamic_scaling_enabled = false;
        snap.current_cpu_pct = Some(20.0);
        assert_eq!(task_ids(&plan_refills(&policy, &snap, &queue)), ["a", "b"]);
    }
}
