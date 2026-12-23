//! Admission of one new agent, open PR, or queued item against live engine settings.
//! Pass current counts including reservations, or None for stale or missing data.
//! Callers must check and reserve together. Slot refill targets and disk floors
//! govern refill planning and storage operations separately.
#![forbid(unsafe_code)]

use crate::toggles::ToggleState;
use fw_core::{
    policy_eval::CallerRole,
    resource_scaling::ResourceScalingResult,
    slot_refill::{ProviderGateDecision, SlotRefillPolicy},
};
use serde::Serialize;
use std::num::NonZeroU32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Limit {
    MaxConcurrentAgents,
    MaxOpenPrs,
    MaxBacklogItems,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum Denial {
    LimitReached {
        limit: Limit,
        current: usize,
        maximum: u32,
    },
    CountUnavailable {
        limit: Limit,
        maximum: u32,
    },
    ProviderPacing {
        decision: ProviderGateDecision,
    },
}

fn check(limit: Limit, cap: Option<NonZeroU32>, count: Option<usize>) -> Result<(), Denial> {
    let Some(maximum) = cap.map(NonZeroU32::get) else {
        return Ok(());
    };
    let current = count.ok_or(Denial::CountUnavailable { limit, maximum })?;
    if current >= maximum as usize {
        return Err(Denial::LimitReached {
            limit,
            current,
            maximum,
        });
    }
    Ok(())
}

/// Refill-only ceilings must not restrict manually started work.
pub(crate) fn refill_capacity_details(
    state: &ToggleState,
    policy: &SlotRefillPolicy,
    burn_mode: bool,
    ram_pct: Option<f64>,
    cpu_pct: Option<f64>,
) -> ResourceScalingResult {
    let engine_cap = state
        .engine_settings
        .as_ref()
        .and_then(|e| e.limits.max_concurrent_agents)
        .map(|n| n.get() as usize);
    policy.effective_target_slots(burn_mode, ram_pct, cpu_pct, engine_cap)
}

/// Refill-only ceilings must not restrict manually started work.
pub(crate) fn refill_capacity(
    state: &ToggleState,
    policy: &SlotRefillPolicy,
    burn_mode: bool,
    ram_pct: Option<f64>,
    cpu_pct: Option<f64>,
) -> usize {
    refill_capacity_details(state, policy, burn_mode, ram_pct, cpu_pct).effective_slots
}

/// Check current host occupancy, memory, and CPU again inside each backlog claim.
pub(crate) fn admit_refill(
    policy: &SlotRefillPolicy,
    cap: usize,
    active: Option<usize>,
    ram_pct: Option<f64>,
    cpu_pct: Option<f64>,
) -> Result<(), &'static str> {
    let active = active.ok_or("occupancy_unavailable")?;
    if !policy.allows_ram(ram_pct) {
        return Err("ram_guard");
    }
    if !policy.allows_cpu(cpu_pct) {
        return Err("cpu_guard");
    }
    if active >= cap {
        return Err("stream_limit");
    }
    Ok(())
}

/// Check new work across all streams, including starts drawn from the backlog.
/// Use the role of the new run, even when an orchestrator requested a worker.
pub fn admit_agent(
    state: &ToggleState,
    active_agents: Option<usize>,
    open_prs: Option<usize>,
    role: CallerRole,
    pacing: ProviderGateDecision,
) -> Result<(), Denial> {
    check(
        Limit::MaxConcurrentAgents,
        state
            .engine_settings
            .as_ref()
            .and_then(|e| e.limits.max_concurrent_agents),
        active_agents,
    )?;
    admit_open_pr(state, open_prs)?;
    if role != CallerRole::Orchestrator && pacing != ProviderGateDecision::Allow {
        return Err(Denial::ProviderPacing { decision: pacing });
    }
    Ok(())
}

/// Check creation or reopening of a PR. Existing PRs can still be closed or merged.
pub fn admit_open_pr(state: &ToggleState, open_prs: Option<usize>) -> Result<(), Denial> {
    check(
        Limit::MaxOpenPrs,
        state
            .engine_settings
            .as_ref()
            .and_then(|e| e.limits.max_open_prs),
        open_prs,
    )
}

/// Check only operations that grow the queue so a full backlog can still drain.
pub fn admit_backlog_item(state: &ToggleState, queued: Option<usize>) -> Result<(), Denial> {
    check(
        Limit::MaxBacklogItems,
        state
            .engine_settings
            .as_ref()
            .and_then(|e| e.limits.max_backlog_items),
        queued,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use CallerRole::{BackgroundLoop, Orchestrator, Worker};
    use ProviderGateDecision::{Allow, Hold, StepDown};
    use serde_json::json;

    const AGENTS: usize = 3;
    const PRS: usize = 5;
    const BACKLOG: usize = 7;
    const DISK_GB: u16 = 50;
    const TARGET: usize = 2;
    const ONE: usize = 1;
    const EMPTY: Option<usize> = Some(0);

    fn settings() -> ToggleState {
        ToggleState {
            engine_settings: Some(
                serde_json::from_value(json!({
                    "disk_free_gb": DISK_GB, "tailscale_enabled": false, "tailscale_hosts": "",
                    "phone_https_bridge": false, "parallel_streams": null,
                    "slot_refill": {"enabled": true, "min_active_streams": TARGET},
                    "limits": {
                        "max_concurrent_agents": AGENTS,
                        "max_open_prs": PRS,
                        "max_backlog_items": BACKLOG
                    }
                }))
                .unwrap(),
            ),
            ..ToggleState::default()
        }
    }

    fn reached(limit: Limit, current: usize, maximum: usize) -> Result<(), Denial> {
        Err(Denial::LimitReached {
            limit,
            current,
            maximum: maximum as u32,
        })
    }

    #[test]
    fn absent_settings_and_null_caps_require_no_counts() {
        let mut unlimited = settings();
        let engine = unlimited.engine_settings.as_mut().unwrap();
        engine.limits.max_concurrent_agents = None;
        engine.limits.max_open_prs = None;
        engine.limits.max_backlog_items = None;
        for state in [ToggleState::default(), unlimited] {
            for count in [None, Some(usize::MAX)] {
                assert_eq!(admit_agent(&state, count, count, Worker, Allow), Ok(()));
                assert_eq!(admit_open_pr(&state, count), Ok(()));
                assert_eq!(admit_backlog_item(&state, count), Ok(()));
            }
        }
    }

    #[test]
    fn last_slot_is_available_even_at_refill_target() {
        let state = settings();
        let last_pr = Some(PRS - ONE);
        assert_eq!(
            admit_agent(&state, Some(AGENTS - ONE), last_pr, Worker, Allow),
            Ok(())
        );
        assert_eq!(admit_open_pr(&state, last_pr), Ok(()));
        assert_eq!(admit_backlog_item(&state, Some(BACKLOG - ONE)), Ok(()));
    }

    #[test]
    fn concurrency_cap_applies_before_pacing_even_without_refill() {
        let mut state = settings();
        state.engine_settings.as_mut().unwrap().slot_refill.enabled = false;
        for current in [AGENTS, AGENTS + ONE, usize::MAX] {
            for role in [Orchestrator, Worker, BackgroundLoop] {
                assert_eq!(
                    admit_agent(&state, Some(current), Some(PRS), role, Hold),
                    reached(Limit::MaxConcurrentAgents, current, AGENTS)
                );
            }
        }
    }

    #[test]
    fn pr_limit_pauses_new_work_and_pr_creation() {
        let state = settings();
        for current in [PRS, PRS + ONE, usize::MAX] {
            let denied = reached(Limit::MaxOpenPrs, current, PRS);
            assert_eq!(admit_open_pr(&state, Some(current)), denied);
            assert_eq!(
                admit_agent(&state, EMPTY, Some(current), Worker, Allow),
                denied
            );
        }
    }

    #[test]
    fn full_backlog_blocks_growth_but_allows_pickup() {
        let state = settings();
        for current in [BACKLOG, BACKLOG + ONE, usize::MAX] {
            assert_eq!(
                admit_backlog_item(&state, Some(current)),
                reached(Limit::MaxBacklogItems, current, BACKLOG)
            );
        }
        assert_eq!(
            admit_agent(&state, EMPTY, EMPTY, BackgroundLoop, Allow),
            Ok(())
        );
    }

    #[test]
    fn missing_counts_fail_closed_only_for_the_configured_limit() {
        let mut state = settings();
        let missing = |limit, maximum| Err(Denial::CountUnavailable { limit, maximum });
        assert_eq!(
            admit_agent(&state, None, EMPTY, Worker, Allow),
            missing(Limit::MaxConcurrentAgents, AGENTS as u32)
        );
        state
            .engine_settings
            .as_mut()
            .unwrap()
            .limits
            .max_concurrent_agents = None;
        assert_eq!(
            admit_agent(&state, None, None, Worker, Allow),
            missing(Limit::MaxOpenPrs, PRS as u32)
        );
        assert_eq!(
            admit_backlog_item(&state, None),
            missing(Limit::MaxBacklogItems, BACKLOG as u32)
        );
    }

    #[test]
    fn only_orchestrators_bypass_pacing_with_or_without_settings() {
        for state in [ToggleState::default(), settings()] {
            for decision in [StepDown, Hold] {
                assert_eq!(
                    admit_agent(&state, EMPTY, EMPTY, Orchestrator, decision),
                    Ok(())
                );
                for role in [Worker, BackgroundLoop] {
                    assert_eq!(
                        admit_agent(&state, EMPTY, EMPTY, role, decision),
                        Err(Denial::ProviderPacing { decision })
                    );
                }
            }
        }
    }

    #[test]
    fn denial_exposes_the_setting_and_observed_count() {
        let error = admit_open_pr(&settings(), Some(PRS)).unwrap_err();
        assert_eq!(
            serde_json::to_value(error).unwrap(),
            json!({"reason":"limit_reached", "limit":"max_open_prs", "current":PRS, "maximum":PRS})
        );
    }

    #[test]
    fn refill_capacity_scales_with_headroom_and_enforces_hard_caps() {
        let mut unlimited = settings();
        unlimited
            .engine_settings
            .as_mut()
            .unwrap()
            .limits
            .max_concurrent_agents = None;
        let mut policy = SlotRefillPolicy {
            enabled: true,
            target_slots_per_pool: TARGET,
            max_ram_pct: 90.0,
            ..SlotRefillPolicy::default()
        };

        // Low load (RAM 55.8%, CPU 25%): scales 2 -> 3 slots when max_active_streams is None
        let low = refill_capacity_details(&unlimited, &policy, false, Some(55.8), Some(25.0));
        assert_eq!(low.effective_slots, 3);
        assert_eq!(low.headroom_bonus_slots, 1);

        // Very low load (RAM 40%, CPU 20%): scales 2 -> 4 slots
        assert_eq!(
            refill_capacity(&unlimited, &policy, false, Some(40.0), Some(20.0)),
            4
        );

        // Engine max_concurrent_agents (3) clamps dynamic scale-up
        assert_eq!(
            refill_capacity(&settings(), &policy, false, Some(40.0), Some(20.0)),
            AGENTS
        );

        // Explicit max_active_streams (2) clamps dynamic scale-up
        policy.max_active_streams = Some(2);
        assert_eq!(
            refill_capacity(&unlimited, &policy, false, Some(40.0), Some(20.0)),
            2
        );
        policy.max_active_streams = None;

        // Mid load (RAM 72%, CPU 68%): holds steady at base 2
        assert_eq!(
            refill_capacity(&unlimited, &policy, false, Some(72.0), Some(68.0)),
            TARGET
        );

        // High pressure (RAM 85% vs 90%): steps down 2 -> 1
        assert_eq!(
            refill_capacity(&unlimited, &policy, false, Some(85.0), Some(20.0)),
            1
        );

        // Unknown CPU fails closed (no scale-up above base 2)
        assert_eq!(
            refill_capacity(&unlimited, &policy, false, Some(40.0), None),
            TARGET
        );

        // Unknown or capped RAM/CPU returns 0
        assert_eq!(
            refill_capacity(&unlimited, &policy, false, None, Some(20.0)),
            0
        );
        assert_eq!(
            refill_capacity(&unlimited, &policy, false, Some(90.0), Some(20.0)),
            0
        );
        assert_eq!(
            refill_capacity(&unlimited, &policy, false, Some(40.0), Some(85.0)),
            0
        );

        // admit_refill reports distinct guard errors in priority order
        assert_eq!(
            admit_refill(&policy, 0, None, Some(95.0), Some(95.0)),
            Err("occupancy_unavailable")
        );
        assert_eq!(
            admit_refill(&policy, 0, Some(0), Some(90.0), Some(20.0)),
            Err("ram_guard")
        );
        assert_eq!(
            admit_refill(&policy, 0, Some(0), Some(40.0), Some(85.0)),
            Err("cpu_guard")
        );
        assert_eq!(
            admit_refill(&policy, 3, Some(3), Some(55.8), Some(25.0)),
            Err("stream_limit")
        );
        assert_eq!(
            admit_refill(&policy, 3, Some(2), Some(55.8), Some(25.0)),
            Ok(())
        );
    }
}
