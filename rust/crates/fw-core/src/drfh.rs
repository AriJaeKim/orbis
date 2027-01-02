//! Four-resource Weighted Dominant Resource Fairness across Heterogeneous hosts (W-DRFH),
//! Chebyshev bottleneck scoring, Cosine Best-Fit affinity tie-breaking, and 0-heavy-slot
//! EF1 (Envy-Free up to 1 item) concurrent review admission.
//!
//! Single-request daemon placement consumes [`rank_hosts`] and [`admit_ef1_review`];
//! [`select_wdrfh_step`] and [`Ef1ShareCheck`] provide the multi-principal W-DRFH wave
//! fairness primitives for callers tracking per-principal allocations.
#![forbid(unsafe_code)]

use crate::host_guards::{HostGuard, limits_for};
use crate::pacing::burn_plan::{CPU_MAX_PCT, RAM_START_PCT, cpu_ceiling_pct_with_overrides};
use crate::resource_scaling::valid_gate_pct;
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;

/// Hard RAM ceiling percentage (`85.0%`) for 0-heavy-slot EF1 concurrent review admission.
pub const EF1_MAX_RAM_PCT: f64 = RAM_START_PCT;
/// Upper CPU ceiling percentage (`95.0%`) for primary workstation host guards.
pub const EF1_MAX_CPU_PCT: f64 = CPU_MAX_PCT;
/// Conservative secondary host CPU ceiling percentage (`90.0%`).
pub const EF1_SECONDARY_CPU_PCT: f64 = 90.0;
const FULL_PCT: f64 = 100.0;
const TIE_EPSILON: f64 = 1e-9;
/// Micro-unit quantization scale (`1e6`) for transitive total-order score sorting.
const SCORE_QUANTUM_PER_UNIT: f64 = 1_000_000.0;
/// Safe `f64 -> i64` quantization bound (`1e12 * 1e6 = 1e18 < i64::MAX`).
const SCORE_QUANTUM_BOUND: f64 = 1_000_000_000_000.0;

fn canonical_non_neg(v: f64) -> Option<f64> {
    (v.is_finite() && v >= 0.0).then_some(if v == 0.0 { 0.0 } else { v })
}

/// Map any `f64` score to a strictly transitive `Ord` tuple key (`1e-6` resolution).
#[must_use]
pub fn score_order_key(v: f64) -> (i8, i64, u64) {
    if !v.is_finite() {
        (2, 0, v.to_bits())
    } else if v > SCORE_QUANTUM_BOUND {
        (1, 0, v.to_bits())
    } else if v < -SCORE_QUANTUM_BOUND {
        (-1, 0, !v.to_bits())
    } else {
        (0, (v * SCORE_QUANTUM_PER_UNIT).round() as i64, 0)
    }
}

/// Resource dimensions tracked across heterogeneous fleet hosts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceAxis { Cpu, Ram, HeavySlots, DiskHeadroom }

/// Four-resource vector `(cpu, ram, heavy_slots, disk_headroom)`.
/// Any `NaN`, `±Inf`, or negative value is invalid and fails closed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ResourceVec {
    pub cpu: f64,
    pub ram: f64,
    pub heavy_slots: f64,
    pub disk_headroom: f64,
}

impl ResourceVec {
    #[must_use]
    pub fn new(cpu: f64, ram: f64, heavy_slots: f64, disk_headroom: f64) -> Option<Self> {
        Some(Self {
            cpu: canonical_non_neg(cpu)?,
            ram: canonical_non_neg(ram)?,
            heavy_slots: canonical_non_neg(heavy_slots)?,
            disk_headroom: canonical_non_neg(disk_headroom)?,
        })
    }

    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.as_array().into_iter().all(|v| v.is_finite() && v >= 0.0)
    }

    #[must_use]
    pub fn is_valid_host_capacity(&self) -> bool {
        self.is_valid() && self.cpu > 0.0 && self.ram > 0.0 && self.disk_headroom > 0.0
    }

    #[must_use]
    pub fn is_zero(&self) -> bool {
        self.is_valid() && self.as_array().into_iter().all(|v| v == 0.0)
    }

    #[must_use]
    pub fn is_zero_heavy(&self) -> bool {
        self.is_valid() && self.heavy_slots == 0.0
    }

    #[must_use]
    pub const fn as_array(&self) -> [f64; 4] {
        [self.cpu, self.ram, self.heavy_slots, self.disk_headroom]
    }

    #[must_use]
    pub fn checked_add(&self, other: &Self) -> Option<Self> {
        if !self.is_valid() || !other.is_valid() {
            return None;
        }
        Self::new(
            self.cpu + other.cpu,
            self.ram + other.ram,
            self.heavy_slots + other.heavy_slots,
            self.disk_headroom + other.disk_headroom,
        )
    }

    #[must_use]
    pub fn available_from(&self, cap: &Self) -> Option<Self> {
        if !self.is_valid() || !cap.is_valid_host_capacity() {
            return None;
        }
        Self::new(
            (cap.cpu - self.cpu).max(0.0),
            (cap.ram - self.ram).max(0.0),
            (cap.heavy_slots - self.heavy_slots).max(0.0),
            (cap.disk_headroom - self.disk_headroom).max(0.0),
        )
    }

    #[must_use]
    pub fn normalize_by(&self, cap: &Self) -> Option<Self> {
        if !self.is_valid() || !cap.is_valid_host_capacity() {
            return None;
        }
        let heavy = if cap.heavy_slots == 0.0 {
            if self.heavy_slots == 0.0 { 0.0 } else { return None }
        } else {
            self.heavy_slots / cap.heavy_slots
        };
        Self::new(self.cpu / cap.cpu, self.ram / cap.ram, heavy, self.disk_headroom / cap.disk_headroom)
    }
}

/// Chebyshev bottleneck score: `max_r (used_r + req_r) / cap_r` across all 4 resources.
#[must_use]
pub fn chebyshev_bottleneck(used: &ResourceVec, req: &ResourceVec, cap: &ResourceVec) -> Option<f64> {
    let norm = used.checked_add(req)?.normalize_by(cap)?;
    Some(norm.as_array().into_iter().fold(0.0_f64, f64::max))
}

/// Cosine Best-Fit affinity in `[0.0, 1.0]` between normalized demand and available vectors.
#[must_use]
pub fn cosine_best_fit(demand_norm: &ResourceVec, avail_norm: &ResourceVec) -> Option<f64> {
    if !demand_norm.is_valid() || !avail_norm.is_valid() {
        return None;
    }
    let (d, a) = (demand_norm.as_array(), avail_norm.as_array());
    let max_d = d.into_iter().fold(0.0_f64, f64::max);
    let max_a = a.into_iter().fold(0.0_f64, f64::max);
    if max_d == 0.0 || max_a == 0.0 {
        return Some(0.0);
    }
    let (mut dot, mut norm_d_sq, mut norm_a_sq) = (0.0_f64, 0.0_f64, 0.0_f64);
    for i in 0..4 {
        let (di, ai) = (d[i] / max_d, a[i] / max_a);
        dot += di * ai;
        norm_d_sq += di * di;
        norm_a_sq += ai * ai;
    }
    let denom = (norm_d_sq * norm_a_sq).sqrt();
    if !denom.is_finite() || denom <= 0.0 {
        return Some(0.0);
    }
    Some((dot / denom).clamp(0.0, 1.0))
}

/// Resolved RAM and CPU guard thresholds for 0-heavy-slot EF1 concurrent review admission.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Ef1HostLimits {
    pub max_ram_pct: f64,
    pub max_cpu_pct: f64,
}

impl Default for Ef1HostLimits {
    fn default() -> Self {
        Self { max_ram_pct: EF1_MAX_RAM_PCT, max_cpu_pct: EF1_SECONDARY_CPU_PCT }
    }
}

impl Ef1HostLimits {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        valid_gate_pct(self.max_ram_pct)
            && self.max_ram_pct <= EF1_MAX_RAM_PCT
            && valid_gate_pct(self.max_cpu_pct)
            && self.max_cpu_pct <= EF1_MAX_CPU_PCT
    }

    #[must_use]
    pub fn resolve(
        host_names: &[&str],
        guards: &[HostGuard],
        policy_max_ram_pct: f64,
        policy_max_cpu_pct: f64,
    ) -> Option<Self> {
        let env_spec = std::env::var("ORBIS_HOST_CPU_CEILINGS").ok();
        Self::resolve_with_cpu_overrides(
            host_names, guards, policy_max_ram_pct, policy_max_cpu_pct, env_spec.as_deref(),
        )
    }

    #[must_use]
    pub fn resolve_with_cpu_overrides(
        host_names: &[&str],
        guards: &[HostGuard],
        policy_max_ram_pct: f64,
        policy_max_cpu_pct: f64,
        cpu_overrides: Option<&str>,
    ) -> Option<Self> {
        if !valid_gate_pct(policy_max_ram_pct) || !valid_gate_pct(policy_max_cpu_pct) {
            return None;
        }
        let guard = limits_for(guards, host_names);
        let raw_ram = guard.max_ram_pct.map_or(policy_max_ram_pct, f64::from);
        let env_cpu = host_names
            .iter()
            .filter(|name| !name.is_empty() && **name != "local")
            .map(|name| cpu_ceiling_pct_with_overrides(name, cpu_overrides))
            .fold(EF1_MAX_CPU_PCT, f64::min);
        let raw_cpu = guard.max_cpu_pct.map_or(policy_max_cpu_pct, f64::from);
        let limits = Self {
            max_ram_pct: raw_ram.min(EF1_MAX_RAM_PCT),
            max_cpu_pct: raw_cpu.min(env_cpu).min(EF1_MAX_CPU_PCT),
        };
        limits.is_valid().then_some(limits)
    }
}

/// Denial reason returned by [`admit_ef1_review`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ef1Denial {
    InvalidTelemetry, RequiresHeavySlots, RamGuard, CpuGuard, DiskGuard, EnvyViolation,
}

/// Competing weighted dominant shares for multi-principal EF1 verification.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ef1ShareCheck {
    pub reviewer_pre_weighted_share: f64,
    pub min_competing_weighted_share: f64,
}

/// Admit a 0-heavy-slot read-only review (`req.heavy_slots == 0.0`) under EF1 without
/// starving behind full heavy build slots, while enforcing RAM (`<= 85%`), per-host CPU
/// (`<= 95%` / `<= 90%`), and disk headroom guards.
pub fn admit_ef1_review(
    used: &ResourceVec,
    req: &ResourceVec,
    cap: &ResourceVec,
    limits: Ef1HostLimits,
    share_check: Option<Ef1ShareCheck>,
) -> Result<f64, Ef1Denial> {
    if !used.is_valid()
        || !req.is_valid()
        || !cap.is_valid_host_capacity()
        || !limits.is_valid()
        || used.ram > FULL_PCT
        || used.cpu > FULL_PCT
    {
        return Err(Ef1Denial::InvalidTelemetry);
    }
    if req.heavy_slots > 0.0 {
        return Err(Ef1Denial::RequiresHeavySlots);
    }
    let projected = used.checked_add(req).ok_or(Ef1Denial::InvalidTelemetry)?;
    let ram_limit = limits.max_ram_pct.min(EF1_MAX_RAM_PCT).min(cap.ram);
    let cpu_limit = limits.max_cpu_pct.min(EF1_MAX_CPU_PCT).min(cap.cpu);
    if ram_limit <= 0.0 || cpu_limit <= 0.0 {
        return Err(Ef1Denial::InvalidTelemetry);
    }
    if projected.ram > ram_limit {
        return Err(Ef1Denial::RamGuard);
    }
    if projected.cpu > cpu_limit {
        return Err(Ef1Denial::CpuGuard);
    }
    if projected.disk_headroom > cap.disk_headroom {
        return Err(Ef1Denial::DiskGuard);
    }
    if let Some(shares) = share_check {
        let (Some(own), Some(peer)) = (
            canonical_non_neg(shares.reviewer_pre_weighted_share),
            canonical_non_neg(shares.min_competing_weighted_share),
        ) else {
            return Err(Ef1Denial::InvalidTelemetry);
        };
        if own > peer + TIE_EPSILON {
            return Err(Ef1Denial::EnvyViolation);
        }
    }
    let bottleneck = (projected.cpu / cpu_limit)
        .max(projected.ram / ram_limit)
        .max(projected.disk_headroom / cap.disk_headroom);
    bottleneck.is_finite().then_some(bottleneck).ok_or(Ef1Denial::InvalidTelemetry)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DrfhHost {
    pub host_id: String,
    pub used: ResourceVec,
    pub capacity: ResourceVec,
    pub weight: f64,
    pub ef1_limits: Ef1HostLimits,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DrfhPrincipal {
    pub principal_id: String,
    pub weight: f64,
    pub allocated: ResourceVec,
    pub demand: ResourceVec,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DrfhHostChoice {
    pub host_id: String,
    pub chebyshev_score: f64,
    pub pre_dominant_score: f64,
    pub active_bottleneck: f64,
    pub weighted_chebyshev: f64,
    pub cosine_affinity: f64,
    pub ef1_review_admitted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DrfhPlacement {
    pub principal_id: String,
    pub dominant_axis: ResourceAxis,
    pub weighted_dominant_share: f64,
    pub host: DrfhHostChoice,
}

#[must_use]
pub fn cluster_capacity(hosts: &[DrfhHost]) -> Option<ResourceVec> {
    if hosts.is_empty() {
        return None;
    }
    let mut total = ResourceVec::default();
    for h in hosts {
        if h.host_id.is_empty() || !h.weight.is_finite() || h.weight <= 0.0
            || !h.capacity.is_valid_host_capacity() || !h.used.is_valid()
        {
            return None;
        }
        total = total.checked_add(&h.capacity)?;
    }
    total.is_valid_host_capacity().then_some(total)
}

#[must_use]
pub fn dominant_share(allocated: &ResourceVec, cluster_cap: &ResourceVec) -> Option<(ResourceAxis, f64)> {
    let norm = allocated.normalize_by(cluster_cap)?;
    let mut best = (ResourceAxis::Cpu, norm.cpu);
    for pair in [
        (ResourceAxis::Ram, norm.ram),
        (ResourceAxis::HeavySlots, norm.heavy_slots),
        (ResourceAxis::DiskHeadroom, norm.disk_headroom),
    ] {
        if pair.1 > best.1 {
            best = pair;
        }
    }
    Some(best)
}

#[must_use]
pub fn weighted_dominant_share(allocated: &ResourceVec, cluster_cap: &ResourceVec, weight: f64) -> Option<f64> {
    if !weight.is_finite() || weight <= 0.0 {
        return None;
    }
    let weighted = dominant_share(allocated, cluster_cap)?.1 / weight;
    weighted.is_finite().then_some(weighted)
}

/// Rank admissible hosts by weighted Chebyshev bottleneck, then active non-heavy
/// bottleneck (when saturated heavy slots tie on 0-heavy-slot reviews), then Cosine Best-Fit.
#[must_use]
pub fn rank_hosts(
    hosts: &[DrfhHost],
    req: &ResourceVec,
    affinity_hint: Option<&ResourceVec>,
    ef1_share: Option<Ef1ShareCheck>,
) -> Vec<DrfhHostChoice> {
    if !req.is_valid() || affinity_hint.is_some_and(|h| !h.is_valid()) {
        return Vec::new();
    }
    let zero = ResourceVec::default();
    let mut choices = Vec::with_capacity(hosts.len());
    for host in hosts {
        if host.host_id.is_empty() || !host.weight.is_finite() || host.weight <= 0.0
            || !host.used.is_valid() || !host.capacity.is_valid_host_capacity()
        {
            continue;
        }
        let Some(chebyshev_score) = chebyshev_bottleneck(&host.used, req, &host.capacity) else { continue };
        let Some(pre_dominant_score) = chebyshev_bottleneck(&host.used, &zero, &host.capacity) else { continue };
        let (active_bottleneck, ef1_review_admitted) = if req.is_zero_heavy() {
            let Ok(ef1) = admit_ef1_review(&host.used, req, &host.capacity, host.ef1_limits, ef1_share) else {
                continue;
            };
            let over_heavy = host.capacity.heavy_slots > 0.0 && host.used.heavy_slots >= host.capacity.heavy_slots;
            (ef1, over_heavy)
        } else {
            if chebyshev_score > 1.0 {
                continue;
            }
            (chebyshev_score, false)
        };
        let post_clamped = if req.is_zero_heavy() { chebyshev_score.min(1.0) } else { chebyshev_score };
        let weighted_chebyshev = post_clamped / host.weight;
        if !weighted_chebyshev.is_finite() {
            continue;
        }
        let Some(avail_norm) = host.used.available_from(&host.capacity).and_then(|a| a.normalize_by(&host.capacity)) else {
            continue;
        };
        let demand_norm = affinity_hint.copied().or_else(|| req.normalize_by(&host.capacity));
        let Some(cosine_affinity) = demand_norm.and_then(|d| cosine_best_fit(&d, &avail_norm)) else { continue };
        choices.push(DrfhHostChoice {
            host_id: host.host_id.clone(),
            chebyshev_score,
            pre_dominant_score,
            active_bottleneck,
            weighted_chebyshev,
            cosine_affinity,
            ef1_review_admitted,
        });
    }
    let zero_heavy = req.is_zero_heavy();
    let sort_key = |c: &DrfhHostChoice| {
        (
            score_order_key(c.weighted_chebyshev),
            c.ef1_review_admitted,
            if zero_heavy { score_order_key(c.active_bottleneck) } else { (0, 0, 0) },
            Reverse(score_order_key(c.cosine_affinity)),
        )
    };
    choices.sort_by(|a, b| sort_key(a).cmp(&sort_key(b)).then_with(|| a.host_id.cmp(&b.host_id)));
    choices
}

/// Library primitive for multi-principal wave schedulers: selects the next W-DRFH
/// `(principal, host)` placement across heterogeneous hosts with EF1 share checks.
#[must_use]
pub fn select_wdrfh_step(hosts: &[DrfhHost], principals: &[DrfhPrincipal]) -> Option<DrfhPlacement> {
    let total_cap = cluster_capacity(hosts)?;
    if principals.is_empty() {
        return None;
    }
    let mut shares = Vec::with_capacity(principals.len());
    for p in principals {
        if p.principal_id.is_empty() || !p.demand.is_valid() {
            return None;
        }
        let (axis, _) = dominant_share(&p.allocated, &total_cap)?;
        let w_share = weighted_dominant_share(&p.allocated, &total_cap, p.weight)?;
        let post_share = weighted_dominant_share(&p.allocated.checked_add(&p.demand)?, &total_cap, p.weight)?;
        shares.push((axis, w_share, post_share));
    }
    let feasible: Vec<bool> = principals
        .iter()
        .map(|p| !p.demand.is_zero() && !rank_hosts(hosts, &p.demand, None, None).is_empty())
        .collect();
    let principal_key = |idx: usize, w_share: f64, post_share: f64| {
        (
            score_order_key(w_share),
            score_order_key(post_share),
            Reverse(score_order_key(principals[idx].weight)),
            principals[idx].principal_id.as_str(),
        )
    };
    let mut best: Option<(usize, f64, f64, DrfhHostChoice)> = None;
    for (i, p) in principals.iter().enumerate() {
        if !feasible[i] {
            continue;
        }
        let (_, w_share, post_share) = shares[i];
        let ef1_share = p.demand.is_zero_heavy().then(|| {
            principals.iter().enumerate()
                .filter(|(j, _)| *j != i && feasible[*j])
                .map(|(j, _)| shares[j].1)
                .reduce(f64::min)
                .map(|min_competing_weighted_share| Ef1ShareCheck {
                    reviewer_pre_weighted_share: w_share,
                    min_competing_weighted_share,
                })
        }).flatten();
        let Some(host) = rank_hosts(hosts, &p.demand, None, ef1_share).into_iter().next() else { continue };
        let wins = best.as_ref().is_none_or(|(b_idx, b_share, b_post, _)| {
            principal_key(i, w_share, post_share) < principal_key(*b_idx, *b_share, *b_post)
        });
        if wins {
            best = Some((i, w_share, post_share, host));
        }
    }
    let (idx, weighted_dominant_share, _, host) = best?;
    Some(DrfhPlacement {
        principal_id: principals[idx].principal_id.clone(),
        dominant_axis: shares[idx].0,
        weighted_dominant_share,
        host,
    })
}

#[cfg(test)]
#[path = "drfh_tests.rs"]
mod tests;
