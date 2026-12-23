//! Layer 3: hysteresis load-state machine.
//!
//! Escalation (toward `Degraded` / `Throttled`) happens as soon as an enter
//! threshold is crossed. Improvement needs the matching, stricter exit
//! threshold *and* a minimum dwell time, so routing never flaps around a
//! single threshold.

use super::{
    config::{DriftConfig, MIN_SAMPLES_FOR_STATE},
    telemetry::Assessment,
};
use serde::{Deserialize, Serialize};

const MS_PER_SEC: i64 = 1000;

/// Advisory load state of one `(provider, model, task_kind)`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoadState {
    /// Too few samples to judge; routing uses the base prior unchanged.
    #[default]
    Unknown,
    Optimal,
    Degraded,
    Throttled,
    Recovering,
}

impl LoadState {
    /// States in which a recovery probe (canary or routed turn) may be due.
    #[must_use]
    pub fn is_unhealthy(self) -> bool {
        matches!(self, Self::Degraded | Self::Throttled)
    }
}

/// Persisted state machine position.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoadTracker {
    pub state: LoadState,
    pub since_ms: i64,
    pub consecutive_healthy: u32,
}

/// One state change, for the bounded history ring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Transition {
    pub from: LoadState,
    pub to: LoadState,
}

struct Signals {
    throttle_enter: bool,
    throttle_clear: bool,
    degraded_enter: bool,
    healthy: bool,
}

pub(super) fn throttle_clear(a: &Assessment, cfg: &DriftConfig) -> bool {
    a.server_error_rate
        .is_none_or(|e| e <= cfg.throttled_exit_error_rate)
}

fn signals(a: &Assessment, cfg: &DriftConfig) -> Signals {
    let throttle_enter = a
        .server_error_rate
        .is_some_and(|e| e >= cfg.throttled_enter_error_rate);
    let throttle_clear = throttle_clear(a, cfg);
    let degraded_enter = a.health.is_some_and(|h| h < cfg.degraded_enter_health);
    let healthy = throttle_clear && a.health.is_some_and(|h| h >= cfg.degraded_exit_health);
    Signals {
        throttle_enter,
        throttle_clear,
        degraded_enter,
        healthy,
    }
}

impl LoadTracker {
    fn dwell_ok(&self, cfg: &DriftConfig, now_ms: i64) -> bool {
        let dwell_ms = i64::try_from(cfg.min_state_dwell_secs)
            .unwrap_or(i64::MAX)
            .saturating_mul(MS_PER_SEC);
        now_ms.saturating_sub(self.since_ms) >= dwell_ms
    }

    fn enter(&mut self, to: LoadState, now_ms: i64) -> Option<Transition> {
        if to == self.state {
            return None;
        }
        let from = self.state;
        self.state = to;
        self.since_ms = now_ms;
        self.consecutive_healthy = 0;
        Some(Transition { from, to })
    }

    /// Advance on a fresh passive assessment.
    pub fn step(
        &mut self,
        a: &Assessment,
        samples: u32,
        cfg: &DriftConfig,
        now_ms: i64,
    ) -> Option<Transition> {
        let s = signals(a, cfg);
        let dwell_ok = self.dwell_ok(cfg, now_ms);
        match self.state {
            LoadState::Unknown => {
                if samples < MIN_SAMPLES_FOR_STATE || a.health.is_none() {
                    return None;
                }
                let to = if s.throttle_enter {
                    LoadState::Throttled
                } else if s.degraded_enter {
                    LoadState::Degraded
                } else {
                    LoadState::Optimal
                };
                self.enter(to, now_ms)
            }
            LoadState::Optimal => {
                if s.throttle_enter {
                    self.enter(LoadState::Throttled, now_ms)
                } else if s.degraded_enter {
                    self.enter(LoadState::Degraded, now_ms)
                } else {
                    None
                }
            }
            LoadState::Degraded => {
                if s.throttle_enter {
                    self.enter(LoadState::Throttled, now_ms)
                } else if dwell_ok && s.healthy {
                    self.enter(LoadState::Recovering, now_ms)
                } else {
                    None
                }
            }
            LoadState::Throttled => {
                if !dwell_ok || !s.throttle_clear || a.health.is_none() {
                    None
                } else if s.healthy {
                    self.enter(LoadState::Recovering, now_ms)
                } else {
                    // Errors cleared, but health is low or still inside the hysteresis
                    // band: no longer throttled, and not yet healthy enough to recover.
                    self.enter(LoadState::Degraded, now_ms)
                }
            }
            LoadState::Recovering => {
                if s.throttle_enter {
                    self.enter(LoadState::Throttled, now_ms)
                } else if s.degraded_enter {
                    self.enter(LoadState::Degraded, now_ms)
                } else if s.healthy {
                    self.consecutive_healthy = self.consecutive_healthy.saturating_add(1);
                    if self.consecutive_healthy >= cfg.recovery_confirm_samples {
                        self.enter(LoadState::Optimal, now_ms)
                    } else {
                        None
                    }
                } else {
                    self.consecutive_healthy = 0;
                    None
                }
            }
        }
    }

    /// Apply a graded micro-canary. Only a real pass, after the dwell time,
    /// can promote an unhealthy model to `Recovering`; a failure restarts the
    /// dwell clock so a failing model is not re-probed into routing early.
    pub fn apply_canary(
        &mut self,
        passed: bool,
        cfg: &DriftConfig,
        now_ms: i64,
    ) -> Option<Transition> {
        if !self.state.is_unhealthy() {
            return None;
        }
        if !passed {
            self.since_ms = now_ms;
            return None;
        }
        if self.dwell_ok(cfg, now_ms) {
            self.enter(LoadState::Recovering, now_ms)
        } else {
            None
        }
    }
}
