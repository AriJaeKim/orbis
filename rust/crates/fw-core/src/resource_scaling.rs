//! Pure, deterministic resource-aware dynamic slot scaling for Fleet Watch
//! slot refill and workload balancing.
//!
//! Computes effective slot capacity from a configured base/floor, optional
//! hard ceiling, and live host RAM/CPU utilization relative to their gates:
//! - At or above either gate (`ram_pct >= max_ram_pct` or `cpu_pct >= max_cpu_pct`),
//!   effective capacity is `0` (`gated = true`).
//! - Missing (`None`) telemetry fails closed: never scales UP above `base_slots`,
//!   and gates when the caller marks that dimension as required. Malformed
//!   telemetry (`NaN`, `Inf`, `< 0.0`, `> 100.0`) always fails closed (`gated = true`).
//! - When any known dimension enters its step-down margin near the gate,
//!   effective capacity steps down smoothly toward `1` (never `0` while strictly
//!   below both gates).
//! - When both RAM and CPU telemetry are known, `allow_scale_up` is enabled,
//!   and both dimensions have headroom beyond the steady band, bonus slots unlock
//!   by the bottleneck (minimum) headroom step, bounded by the dynamic multiplier,
//!   maximum bonus cap, and any explicit `hard_cap`.
#![forbid(unsafe_code)]

/// Full utilization percentage upper bound (100%).
pub const FULL_UTILIZATION_PCT: f64 = 100.0;
/// Default host CPU gate percentage when a policy does not specify one.
pub const DEFAULT_MAX_CPU_PCT: f64 = 85.0;
/// RAM headroom margin below `max_ram_pct` within which slots step down toward 1.
pub const RAM_STEP_DOWN_MARGIN_PCT: f64 = 10.0;
/// CPU headroom margin below `max_cpu_pct` within which slots step down toward 1.
pub const CPU_STEP_DOWN_MARGIN_PCT: f64 = 10.0;
/// Additional RAM headroom percentage above the step-down margin required per +1 bonus slot.
pub const RAM_HEADROOM_STEP_PCT: f64 = 15.0;
/// Additional CPU headroom percentage above the step-down margin required per +1 bonus slot.
pub const CPU_HEADROOM_STEP_PCT: f64 = 15.0;
/// Maximum multiplier applied to `base_slots` during dynamic scale-up.
pub const MAX_DYNAMIC_SCALE_MULTIPLIER: usize = 3;
/// Absolute upper bound on dynamic bonus slots added above `base_slots`.
pub const MAX_DYNAMIC_BONUS_SLOTS: usize = 8;
/// Headroom may raise a heavy-job base to this many jobs. A higher base is kept as is.
pub const MAX_SCALED_HEAVY_JOBS: usize = 16;

/// Input parameters for deterministic resource-aware slot scaling.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResourceScalingInput {
    /// Configured base / floor slot count (e.g. `min_active_streams` or `max_heavy_jobs`).
    pub base_slots: usize,
    /// Minimum slot floor during high-pressure step-down (strictly below gates). Defaults to `1`.
    pub min_step_down_floor: usize,
    /// Optional explicit hard upper cap (e.g. `max_active_streams`, `max_concurrent_agents`, `MAX_HEAVY_JOBS_PER_NODE`).
    pub hard_cap: Option<usize>,
    /// Live host RAM utilization percentage (`0.0..=100.0`), or `None` if unknown/stale.
    pub ram_pct: Option<f64>,
    /// Configured RAM gate percentage (`(0.0..=100.0]`). Work is denied at `ram_pct >= max_ram_pct`.
    pub max_ram_pct: f64,
    /// Live host CPU utilization percentage (`0.0..=100.0`), or `None` if unknown/stale.
    pub cpu_pct: Option<f64>,
    /// Configured CPU gate percentage (`(0.0..=100.0]`). Work is denied at `cpu_pct >= max_cpu_pct`.
    pub max_cpu_pct: f64,
    /// Whether abundant RAM/CPU headroom may scale effective slots above `base_slots`.
    /// High-pressure step-down and hard RAM/CPU gates remain active even when `false`.
    pub allow_scale_up: bool,
    /// When `true`, missing (`None`) RAM telemetry fails closed (`gated = true`, `effective_slots = 0`).
    pub require_known_ram: bool,
    /// When `true`, missing (`None`) CPU telemetry fails closed (`gated = true`, `effective_slots = 0`).
    pub require_known_cpu: bool,
}

/// Output of deterministic resource-aware slot scaling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceScalingResult {
    /// Effective slot capacity after scale-up, pressure step-down, and hard-cap clamping.
    pub effective_slots: usize,
    /// Bonus slots added above `base_slots` from abundant resource headroom.
    pub headroom_bonus_slots: usize,
    /// Slots stepped down below `base_slots` due to approaching RAM/CPU gates.
    pub pressure_step_down_slots: usize,
    /// `true` when blocked at/above RAM or CPU gate or by invalid/missing required telemetry.
    pub gated: bool,
}

impl ResourceScalingResult {
    const fn gated() -> Self {
        Self {
            effective_slots: 0,
            headroom_bonus_slots: 0,
            pressure_step_down_slots: 0,
            gated: true,
        }
    }
}

/// Returns `true` when `pct` is finite and within `0.0..=100.0`.
#[must_use]
pub fn valid_utilization_pct(pct: f64) -> bool {
    pct.is_finite() && (0.0..=FULL_UTILIZATION_PCT).contains(&pct)
}

/// Returns `true` when a gate threshold is finite and within `(0.0..=100.0]`.
#[must_use]
pub fn valid_gate_pct(pct: f64) -> bool {
    pct.is_finite() && pct > 0.0 && pct <= FULL_UTILIZATION_PCT
}

/// Returns `true` when a known reading is within the step-down margin of its gate, or past it.
#[must_use]
pub fn in_step_down_band(pct: Option<f64>, gate_pct: f64, margin_pct: f64) -> bool {
    pct.is_some_and(|pct| pct.is_finite() && gate_pct - pct < margin_pct)
}

/// Combine two optional hard caps by taking the stricter (minimum) bound.
#[must_use]
pub fn combine_hard_caps(a: Option<usize>, b: Option<usize>) -> Option<usize> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

/// Deterministically compute effective slot capacity from live RAM/CPU headroom.
#[must_use]
pub fn scale_slots(input: ResourceScalingInput) -> ResourceScalingResult {
    if input.base_slots == 0
        || !valid_gate_pct(input.max_ram_pct)
        || !valid_gate_pct(input.max_cpu_pct)
    {
        return ResourceScalingResult::gated();
    }

    let ram = match input.ram_pct {
        Some(pct) if valid_utilization_pct(pct) => Some(pct),
        Some(_) => return ResourceScalingResult::gated(),
        None if input.require_known_ram => return ResourceScalingResult::gated(),
        None => None,
    };
    let cpu = match input.cpu_pct {
        Some(pct) if valid_utilization_pct(pct) => Some(pct),
        Some(_) => return ResourceScalingResult::gated(),
        None if input.require_known_cpu => return ResourceScalingResult::gated(),
        None => None,
    };

    if ram.is_some_and(|pct| pct >= input.max_ram_pct)
        || cpu.is_some_and(|pct| pct >= input.max_cpu_pct)
    {
        return ResourceScalingResult::gated();
    }

    let ram_headroom = ram.map(|pct| input.max_ram_pct - pct);
    let cpu_headroom = cpu.map(|pct| input.max_cpu_pct - pct);

    let ram_ratio = match ram_headroom {
        Some(headroom) if headroom < RAM_STEP_DOWN_MARGIN_PCT => {
            headroom / RAM_STEP_DOWN_MARGIN_PCT
        }
        _ => 1.0,
    };
    let cpu_ratio = match cpu_headroom {
        Some(headroom) if headroom < CPU_STEP_DOWN_MARGIN_PCT => {
            headroom / CPU_STEP_DOWN_MARGIN_PCT
        }
        _ => 1.0,
    };
    let pressure_ratio = ram_ratio.min(cpu_ratio);

    if pressure_ratio < 1.0 {
        let floor = input.min_step_down_floor.clamp(1, input.base_slots);
        let stepped = ((input.base_slots as f64) * pressure_ratio).floor() as usize;
        let stepped = stepped.clamp(floor, input.base_slots);
        let effective_slots = input.hard_cap.map_or(stepped, |cap| stepped.min(cap));
        return ResourceScalingResult {
            effective_slots,
            headroom_bonus_slots: 0,
            pressure_step_down_slots: input.base_slots.saturating_sub(stepped),
            gated: false,
        };
    }

    let raw_bonus = if input.allow_scale_up
        && let (Some(ram_h), Some(cpu_h)) = (ram_headroom, cpu_headroom)
    {
        let ram_bonus = ((ram_h - RAM_STEP_DOWN_MARGIN_PCT).max(0.0) / RAM_HEADROOM_STEP_PCT)
            .floor() as usize;
        let cpu_bonus = ((cpu_h - CPU_STEP_DOWN_MARGIN_PCT).max(0.0) / CPU_HEADROOM_STEP_PCT)
            .floor() as usize;
        ram_bonus.min(cpu_bonus)
    } else {
        0
    };

    let dynamic_ceiling = input
        .base_slots
        .saturating_mul(MAX_DYNAMIC_SCALE_MULTIPLIER)
        .min(input.base_slots.saturating_add(MAX_DYNAMIC_BONUS_SLOTS));
    let uncapped_effective = input
        .base_slots
        .saturating_add(raw_bonus)
        .min(dynamic_ceiling);
    let effective_slots = input
        .hard_cap
        .map_or(uncapped_effective, |cap| uncapped_effective.min(cap));

    ResourceScalingResult {
        effective_slots,
        headroom_bonus_slots: effective_slots.saturating_sub(input.base_slots),
        pressure_step_down_slots: 0,
        gated: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_input() -> ResourceScalingInput {
        ResourceScalingInput {
            base_slots: 2,
            min_step_down_floor: 1,
            hard_cap: None,
            ram_pct: Some(55.8),
            max_ram_pct: 90.0,
            cpu_pct: Some(25.0),
            max_cpu_pct: DEFAULT_MAX_CPU_PCT,
            allow_scale_up: true,
            require_known_ram: true,
            require_known_cpu: false,
        }
    }

    #[test]
    fn low_load_scales_up_proportionally_to_bottleneck_headroom() {
        // Ariel's scenario: RAM 55.8% vs 90% (34.2% headroom -> +1), CPU 25% vs 85% (60% -> +3) => +1 -> 3 slots
        let res = scale_slots(base_input());
        assert!(!res.gated);
        assert_eq!(res.effective_slots, 3);
        assert_eq!(res.headroom_bonus_slots, 1);
        assert_eq!(res.pressure_step_down_slots, 0);

        // Very low load: RAM 30% vs 90% (60% -> +3), CPU 20% vs 85% (65% -> +3) => +3 -> 5 slots
        let low = scale_slots(ResourceScalingInput {
            ram_pct: Some(30.0),
            cpu_pct: Some(20.0),
            ..base_input()
        });
        assert_eq!(low.effective_slots, 5);
        assert_eq!(low.headroom_bonus_slots, 3);

        // CPU bottlenecked even when RAM is idle: RAM 20% (+4), CPU 70% (15% headroom -> +0) => steady 2
        let cpu_bound = scale_slots(ResourceScalingInput {
            ram_pct: Some(20.0),
            cpu_pct: Some(70.0),
            ..base_input()
        });
        assert_eq!(cpu_bound.effective_slots, 2);
        assert_eq!(cpu_bound.headroom_bonus_slots, 0);
    }

    #[test]
    fn mid_load_holds_steady_at_configured_base() {
        let res = scale_slots(ResourceScalingInput {
            ram_pct: Some(72.0),
            cpu_pct: Some(68.0),
            ..base_input()
        });
        assert!(!res.gated);
        assert_eq!(res.effective_slots, 2);
        assert_eq!(res.headroom_bonus_slots, 0);
        assert_eq!(res.pressure_step_down_slots, 0);
    }

    #[test]
    fn high_load_steps_down_smoothly_toward_one_before_hard_gate() {
        // Base 3 with max_ram_pct 90:
        // RAM 82% (8% headroom, ratio 0.8) -> floor(2.4) = 2
        let mid_pressure = scale_slots(ResourceScalingInput {
            base_slots: 3,
            ram_pct: Some(82.0),
            cpu_pct: Some(20.0),
            ..base_input()
        });
        assert!(!mid_pressure.gated);
        assert_eq!(mid_pressure.effective_slots, 2);
        assert_eq!(mid_pressure.pressure_step_down_slots, 1);

        // RAM 86% (4% headroom, ratio 0.4) -> floor(1.2) = 1
        let high_pressure = scale_slots(ResourceScalingInput {
            base_slots: 3,
            ram_pct: Some(86.0),
            cpu_pct: Some(20.0),
            ..base_input()
        });
        assert!(!high_pressure.gated);
        assert_eq!(high_pressure.effective_slots, 1);
        assert_eq!(high_pressure.pressure_step_down_slots, 2);

        // RAM 89.9% (still strictly below 90%) -> stays at 1, not 0
        let edge = scale_slots(ResourceScalingInput {
            base_slots: 3,
            ram_pct: Some(89.9),
            cpu_pct: None,
            ..base_input()
        });
        assert!(!edge.gated);
        assert_eq!(edge.effective_slots, 1);

        // CPU pressure steps down even when RAM is idle
        let cpu_pressure = scale_slots(ResourceScalingInput {
            base_slots: 3,
            ram_pct: Some(25.0),
            cpu_pct: Some(81.0),
            ..base_input()
        });
        assert!(!cpu_pressure.gated);
        assert_eq!(cpu_pressure.effective_slots, 1);
        assert_eq!(cpu_pressure.pressure_step_down_slots, 2);
    }

    #[test]
    fn gates_at_or_above_ram_or_cpu_ceiling() {
        for (ram, cpu) in [
            (Some(90.0), Some(10.0)),
            (Some(95.0), Some(10.0)),
            (Some(20.0), Some(85.0)),
            (Some(20.0), Some(99.0)),
        ] {
            let res = scale_slots(ResourceScalingInput {
                ram_pct: ram,
                cpu_pct: cpu,
                ..base_input()
            });
            assert!(res.gated, "expected gated for ram={ram:?} cpu={cpu:?}");
            assert_eq!(res.effective_slots, 0);
        }
    }

    #[test]
    fn unknown_and_malformed_telemetry_fail_closed() {
        // Unknown CPU prevents scale-up (falls back to base) when CPU is not required
        let no_cpu = scale_slots(ResourceScalingInput {
            ram_pct: Some(20.0),
            cpu_pct: None,
            require_known_cpu: false,
            ..base_input()
        });
        assert!(!no_cpu.gated);
        assert_eq!(no_cpu.effective_slots, 2);
        assert_eq!(no_cpu.headroom_bonus_slots, 0);

        // Unknown CPU gates when CPU is required
        let req_cpu = scale_slots(ResourceScalingInput {
            ram_pct: Some(20.0),
            cpu_pct: None,
            require_known_cpu: true,
            ..base_input()
        });
        assert!(req_cpu.gated);
        assert_eq!(req_cpu.effective_slots, 0);

        // Unknown RAM gates when RAM is required, or falls back to base when not required
        let req_ram = scale_slots(ResourceScalingInput {
            ram_pct: None,
            require_known_ram: true,
            ..base_input()
        });
        assert!(req_ram.gated);
        let opt_ram = scale_slots(ResourceScalingInput {
            ram_pct: None,
            require_known_ram: false,
            ..base_input()
        });
        assert!(!opt_ram.gated);
        assert_eq!(opt_ram.effective_slots, 2);
        assert_eq!(opt_ram.headroom_bonus_slots, 0);

        // Malformed values always gate
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.1, 100.1] {
            assert!(
                scale_slots(ResourceScalingInput {
                    ram_pct: Some(bad),
                    ..base_input()
                })
                .gated
            );
            assert!(
                scale_slots(ResourceScalingInput {
                    cpu_pct: Some(bad),
                    ..base_input()
                })
                .gated
            );
        }
    }

    #[test]
    fn respects_hard_caps_multiplier_ceiling_and_allow_scale_up_toggle() {
        // Hard cap clamps scale-up
        let capped = scale_slots(ResourceScalingInput {
            base_slots: 2,
            hard_cap: Some(3),
            ram_pct: Some(10.0),
            cpu_pct: Some(10.0),
            ..base_input()
        });
        assert_eq!(capped.effective_slots, 3);
        assert_eq!(capped.headroom_bonus_slots, 1);

        // Hard cap below base clamps base
        let lower_cap = scale_slots(ResourceScalingInput {
            base_slots: 4,
            hard_cap: Some(2),
            ram_pct: Some(70.0),
            cpu_pct: Some(70.0),
            ..base_input()
        });
        assert_eq!(lower_cap.effective_slots, 2);
        assert_eq!(lower_cap.headroom_bonus_slots, 0);

        // Multiplier cap limits base=1 to at most 3 even with extreme headroom
        let mult_cap = scale_slots(ResourceScalingInput {
            base_slots: 1,
            ram_pct: Some(0.0),
            max_ram_pct: 100.0,
            cpu_pct: Some(0.0),
            max_cpu_pct: 100.0,
            ..base_input()
        });
        assert_eq!(mult_cap.effective_slots, MAX_DYNAMIC_SCALE_MULTIPLIER);

        // allow_scale_up = false disables scale-up but preserves step-down
        let no_up = scale_slots(ResourceScalingInput {
            allow_scale_up: false,
            ram_pct: Some(10.0),
            cpu_pct: Some(10.0),
            ..base_input()
        });
        assert_eq!(no_up.effective_slots, 2);
        assert_eq!(no_up.headroom_bonus_slots, 0);

        let still_steps_down = scale_slots(ResourceScalingInput {
            base_slots: 3,
            allow_scale_up: false,
            ram_pct: Some(86.0),
            cpu_pct: Some(10.0),
            ..base_input()
        });
        assert_eq!(still_steps_down.effective_slots, 1);
    }

    #[test]
    fn scaling_is_monotonically_non_increasing_with_load() {
        let mut prev = usize::MAX;
        for load in (0..=100).step_by(2) {
            let res = scale_slots(ResourceScalingInput {
                base_slots: 3,
                ram_pct: Some(f64::from(load)),
                cpu_pct: Some(f64::from(load)),
                max_ram_pct: 90.0,
                max_cpu_pct: 85.0,
                ..base_input()
            });
            assert!(
                res.effective_slots <= prev,
                "non-monotonic at load={load}: {} > {prev}",
                res.effective_slots
            );
            prev = res.effective_slots;
        }
        assert_eq!(prev, 0);
    }
}
