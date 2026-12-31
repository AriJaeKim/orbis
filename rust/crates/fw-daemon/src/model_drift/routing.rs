//! Layer 3: advisory capability scoring and smooth traffic shifting.
//!
//! Scores are strictly advisory. A user-pinned model is returned as-is,
//! candidates blocked by a deterministic guard (safety, RAM, quota) or by a
//! project's provider restriction are removed before scoring and never
//! re-admitted, and an `Unknown` model keeps its base prior unchanged.

use super::state::LoadState;
use serde::Serialize;

/// Score multiplier while a model is `Optimal`.
pub const OPTIMAL_MULTIPLIER: f64 = 1.0;
/// Score multiplier while a model is `Recovering` (gets traffic back gradually).
pub const RECOVERING_MULTIPLIER: f64 = 0.85;
/// Score multiplier while a model is `Degraded`.
pub const DEGRADED_MULTIPLIER: f64 = 0.6;
/// Score multiplier while a model is `Throttled`.
pub const THROTTLED_MULTIPLIER: f64 = 0.25;
/// Share of the score kept even at zero health, so ranking stays smooth.
pub const HEALTH_FLOOR: f64 = 0.5;
/// Extra factor after a failed micro-canary.
pub const CANARY_FAIL_FACTOR: f64 = 0.5;
/// At most this many unhealthy candidates are flagged for a recovery probe
/// in one ranking, which bounds the traffic sent to a recovering model.
pub const MAX_RECOVERY_PROBES_PER_RANKING: usize = 1;

const REPEATED_502S: usize = 2;
const PROBE_COOLDOWN_MS: i64 = 60_000;
const DEMOTION_WINDOW_MS: i64 = 15 * PROBE_COOLDOWN_MS;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GatewayHealth {
    Normal,
    Demoted,
    ProbeDue,
}

/// Only consecutive verified gateway errors affect the whole provider. A successful
/// recovery clears the streak immediately. Old failures age out without a probe.
pub(crate) fn gateway_health(events: &mut [(i64, u16)], now: i64) -> GatewayHealth {
    events.sort_by_key(|(at, _)| *at);
    let mut recent = events
        .iter()
        .rev()
        .filter(|(at, _)| *at <= now && now.saturating_sub(*at) < DEMOTION_WINDOW_MS)
        .take_while(|(_, status)| *status == 502);
    let Some(&(last, _)) = recent.next() else {
        return GatewayHealth::Normal;
    };
    if recent.count() + 1 < REPEATED_502S {
        GatewayHealth::Normal
    } else if now - last >= PROBE_COOLDOWN_MS {
        GatewayHealth::ProbeDue
    } else {
        GatewayHealth::Demoted
    }
}

/// Live drift view of one candidate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LiveSnapshot {
    pub state: LoadState,
    pub health: Option<f64>,
    pub canary_failed: bool,
    /// Cooldown has elapsed since the model became unhealthy or was last probed.
    pub recovery_probe_eligible: bool,
}

/// Base prior blended with the live snapshot. `None`/`Unknown` keeps the prior.
#[must_use]
pub fn effective_capability_score(base_prior: f64, live: Option<&LiveSnapshot>) -> f64 {
    let base = if base_prior.is_finite() {
        base_prior.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let Some(live) = live else {
        return base;
    };
    let multiplier = match live.state {
        LoadState::Unknown => return base,
        LoadState::Optimal => OPTIMAL_MULTIPLIER,
        LoadState::Recovering => RECOVERING_MULTIPLIER,
        LoadState::Degraded => DEGRADED_MULTIPLIER,
        LoadState::Throttled => THROTTLED_MULTIPLIER,
    };
    let health = live
        .health
        .filter(|h| h.is_finite())
        .unwrap_or(1.0)
        .clamp(0.0, 1.0);
    let health_factor = HEALTH_FLOOR + (1.0 - HEALTH_FLOOR) * health;
    let canary = if live.canary_failed {
        CANARY_FAIL_FACTOR
    } else {
        1.0
    };
    (base * multiplier * health_factor * canary).clamp(0.0, 1.0)
}

/// One routing candidate, with the deterministic guard verdicts already applied.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub provider: String,
    pub model: String,
    pub base_prior: f64,
    pub user_pinned: bool,
    /// Rejected by a safety, RAM or quota guard. Never re-admitted.
    pub guard_blocked: bool,
}

/// Ranked, advisory output.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RankedCandidate {
    pub provider: String,
    pub model: String,
    pub base_prior: f64,
    pub effective_score: f64,
    pub load_state: LoadState,
    pub recovery_probe_due: bool,
    pub user_pinned: bool,
}

/// Rank the eligible candidates best-first.
///
/// `allowed_providers` is the project's provider restriction (if any).
/// `live` looks up a candidate's drift snapshot; return `None` when drift is
/// disabled or the model is untracked.
pub fn rank_eligible_candidates(
    candidates: &[Candidate],
    allowed_providers: Option<&[String]>,
    live: &dyn Fn(&Candidate) -> Option<LiveSnapshot>,
) -> Vec<RankedCandidate> {
    let pinned = candidates.iter().any(|c| c.user_pinned);
    let eligible = candidates
        .iter()
        .filter(|c| !pinned || c.user_pinned)
        .filter(|c| !c.guard_blocked)
        .filter(|c| allowed_providers.is_none_or(|allowed| allowed.contains(&c.provider)));
    if pinned {
        return eligible
            .map(|c| RankedCandidate {
                provider: c.provider.clone(),
                model: c.model.clone(),
                base_prior: c.base_prior,
                effective_score: c.base_prior,
                load_state: live(c).map_or(LoadState::Unknown, |l| l.state),
                recovery_probe_due: false,
                user_pinned: true,
            })
            .collect();
    }
    let mut ranked: Vec<(RankedCandidate, bool)> = eligible
        .map(|c| {
            let snap = live(c);
            let eligible_probe =
                snap.is_some_and(|s| s.state.is_unhealthy() && s.recovery_probe_eligible);
            (
                RankedCandidate {
                    provider: c.provider.clone(),
                    model: c.model.clone(),
                    base_prior: c.base_prior,
                    effective_score: effective_capability_score(c.base_prior, snap.as_ref()),
                    load_state: snap.map_or(LoadState::Unknown, |s| s.state),
                    recovery_probe_due: false,
                    user_pinned: false,
                },
                eligible_probe,
            )
        })
        .collect();
    ranked.sort_by(|a, b| b.0.effective_score.total_cmp(&a.0.effective_score));
    let mut probes = 0;
    for (cand, eligible_probe) in &mut ranked {
        if *eligible_probe && probes < MAX_RECOVERY_PROBES_PER_RANKING {
            cand.recovery_probe_due = true;
            probes += 1;
        }
    }
    ranked.into_iter().map(|(c, _)| c).collect()
}

#[test]
fn repeated_gateway_failures_demote_then_permit_a_recovery_probe() {
    let mut events = [(1, 502), (2, 502)];
    assert_eq!(gateway_health(&mut events[..1], 2), GatewayHealth::Normal);
    assert_eq!(gateway_health(&mut events, 2), GatewayHealth::Demoted);
    assert_eq!(
        gateway_health(&mut events, 2 + PROBE_COOLDOWN_MS),
        GatewayHealth::ProbeDue
    );
    assert_eq!(
        gateway_health(&mut events, 2 + DEMOTION_WINDOW_MS),
        GatewayHealth::Normal
    );
    let mut recovered = [(1, 502), (2, 502), (3, 200)];
    assert_eq!(gateway_health(&mut recovered, 3), GatewayHealth::Normal);
}
