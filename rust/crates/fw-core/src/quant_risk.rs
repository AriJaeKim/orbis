//! Empirical pacing estimates. Rates and budgets use percentage points.
use crate::direct_cli_runner::{Provider, effort_allowed_with_catalog};
use serde_json::Value;
use std::io;

const SECONDS_PER_HOUR: f64 = 3600.0;
const HARD_CAP_PCT: f64 = 85.0;
const FULL_BUDGET_PCT: f64 = 100.0;
const TAIL_DENOMINATOR: usize = 20; // Worst 5%, rounded up to a whole sample.

/// Remaining usable percentage points under both the configured and worker caps.
/// A valid exhausted meter reports zero. Missing or invalid readings stay unknown.
pub fn headroom_pct(used_pct: Option<f64>, configured_cap_pct: f64) -> Option<f64> {
    let used = used_pct?;
    if !(0.0..=FULL_BUDGET_PCT).contains(&used)
        || !(0.0..=FULL_BUDGET_PCT).contains(&configured_cap_pct)
    {
        return None;
    }
    Some((configured_cap_pct.min(HARD_CAP_PCT) - used).max(0.0))
}

#[derive(Debug, PartialEq)]
pub struct TailRisk {
    /// Empirical fraction of scenarios reaching the cap by reset.
    pub exhaustion_probability: f64,
    /// Mean projected consumption in the worst tail, capped at the available budget.
    pub reserve_pct: f64,
}

/// Each sample is an equally likely constant-rate scenario until reset.
/// Expired windows and incomplete samples cannot establish safe headroom.
pub fn tail_risk(
    rates_pct_per_hour: &[f64],
    remaining_pct: f64,
    reset_in_s: f64,
) -> Option<TailRisk> {
    if rates_pct_per_hour.is_empty()
        || !(0.0..=FULL_BUDGET_PCT).contains(&remaining_pct)
        || !reset_in_s.is_finite()
        || reset_in_s <= 0.0
    {
        return None;
    }
    let mut projections = Vec::with_capacity(rates_pct_per_hour.len());
    let mut exhausted = 0;
    for &rate in rates_pct_per_hour {
        let projected = rate * (reset_in_s / SECONDS_PER_HOUR);
        if rate < 0.0 || !projected.is_finite() {
            return None;
        }
        exhausted += usize::from(projected >= remaining_pct);
        projections.push(projected);
    }
    let count = projections.len();
    let tail = count.div_ceil(TAIL_DENOMINATOR);
    projections.select_nth_unstable_by(tail - 1, |a, b| b.total_cmp(a));
    let mean = projections[..tail].iter().sum::<f64>() / tail as f64;
    mean.is_finite().then_some(TailRisk {
        exhaustion_probability: exhausted as f64 / count as f64,
        reserve_pct: mean.min(remaining_pct),
    })
}

const FAST_WEIGHT: f64 = 0.5;
const BASELINE_WEIGHT: f64 = 0.0625;
const WARMUP_SAMPLES: usize = 8;
const CONGESTION_RATIO: f64 = 1.5;

#[derive(Debug, Default)]
pub struct RelativeEwmaRtt {
    fast_ms: f64,
    baseline_ms: f64,
    warmup_ms: [f64; WARMUP_SAMPLES],
    samples: usize,
}

#[derive(Debug, PartialEq)]
pub struct RttDrift {
    pub inflation_ratio: f64,
    pub congested: bool,
}

impl RelativeEwmaRtt {
    /// Keep one tracker per provider. Invalid samples leave both histories unchanged.
    pub fn observe(&mut self, rtt_ms: f64) -> Option<RttDrift> {
        if !rtt_ms.is_finite() || rtt_ms <= 0.0 {
            return None;
        }
        let warming = self.samples < WARMUP_SAMPLES;
        if warming {
            self.warmup_ms[self.samples] = rtt_ms;
            self.samples += 1;
            if self.samples < WARMUP_SAMPLES {
                return None;
            }
            self.warmup_ms.sort_unstable_by(f64::total_cmp);
            let mid = WARMUP_SAMPLES / 2;
            self.baseline_ms = self.warmup_ms[mid - 1].midpoint(self.warmup_ms[mid]);
            self.fast_ms = self.baseline_ms;
        } else {
            self.fast_ms += FAST_WEIGHT * (rtt_ms - self.fast_ms);
        }
        let inflation_ratio = self.fast_ms / self.baseline_ms;
        let congested = inflation_ratio >= CONGESTION_RATIO;
        if !warming && !congested {
            self.baseline_ms += BASELINE_WEIGHT * (rtt_ms - self.baseline_ms);
        }
        inflation_ratio.is_finite().then_some(RttDrift { inflation_ratio, congested })
    }
}

pub struct BurnMeter<'a> {
    pub used_pct: f64,
    pub observed_s: f64,
    pub reset_s: f64,
    pub rates_pct_per_hour: &'a [f64],
}

/// Trusted caller attests the override or burn mode. Neither is deserializable.
pub enum EffortAuthorization<'a> {
    FounderOverride,
    /// Trusted daemon verified both live windows and worker caps at launch.
    LivePreReset,
    VerifiedPreReset {
        profiles: &'a Value,
        now_s: f64,
        five_hour: BurnMeter<'a>,
        weekly: BurnMeter<'a>,
    },
}

impl EffortAuthorization<'_> {
    fn permits(self) -> bool {
        let Self::VerifiedPreReset {
            profiles,
            now_s,
            five_hour,
            weekly,
        } = self
        else {
            return true;
        };
        crate::pacing::gate_pre_reset_burn_active(
            profiles,
            "codex",
            |window| {
                let meter = match window {
                    "five_hour" => &five_hour,
                    "weekly" => &weekly,
                    _ => return None,
                };
                let remaining = headroom_pct(Some(meter.used_pct), HARD_CAP_PCT)?;
                // Include consumption since the last observation in the projection.
                let risk = tail_risk(
                    meter.rates_pct_per_hour,
                    remaining,
                    meter.reset_s - meter.observed_s,
                )?;
                (risk.exhaustion_probability == 0.0 && risk.reserve_pct < remaining).then_some((
                    meter.used_pct,
                    meter.observed_s,
                    meter.reset_s,
                ))
            },
            now_s,
        )
    }
}

/// Called after normal identifier and catalog validation. A catalog cannot grant privileges.
pub fn guard_effort(
    provider: Provider,
    model: &str,
    effort: Option<&str>,
    authorization: Option<EffortAuthorization<'_>>,
) -> io::Result<()> {
    let Some(level @ ("ultra" | "persistent")) = effort else {
        return Ok(());
    };
    if provider == Provider::Codex
        && effort_allowed_with_catalog(model, level, &[])
        && authorization.is_some_and(EffortAuthorization::permits)
    {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "restricted effort requires supported Codex model and trusted authorization",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::direct_cli_runner::{
        build_authorized_request, build_claude_resume_request, build_request_with_catalog,
    };
    use serde_json::json;
    const ASTRA: &str = "gpt-6.3-astra";

    #[test]
    fn warmup_ignores_first_outlier() {
        let mut tracker = RelativeEwmaRtt::default();
        tracker.observe(400.);
        for _ in 1..WARMUP_SAMPLES {
            tracker.observe(100.);
        }
        assert_eq!(tracker.observe(100.).unwrap().inflation_ratio, 1.);
        assert!(tracker.observe(400.).unwrap().congested);
    }

    #[test]
    fn sustained_slowdown_does_not_redefine_baseline() {
        let mut tracker = RelativeEwmaRtt::default();
        for _ in 0..WARMUP_SAMPLES {
            tracker.observe(100.);
        }
        for _ in 0..32 {
            assert!(tracker.observe(400.).unwrap().congested);
        }
    }

    #[test]
    fn unknown_is_not_zero() {
        assert_eq!(headroom_pct(None, 85.), None);
        assert_eq!(headroom_pct(Some(80.), 82.), Some(2.));
        assert_eq!(headroom_pct(Some(85.), 100.), Some(0.));
        assert_eq!(headroom_pct(Some(0.), f64::NAN), None);
        assert!(tail_risk(&[], 1., 1.).is_none());
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.] {
            assert!(tail_risk(&[0., bad], 1., 1.).is_none());
            assert!(tail_risk(&[1.], bad, 1.).is_none());
            assert!(tail_risk(&[1.], 1., bad).is_none());
        }
        assert!(tail_risk(&[1.], 101., 1.).is_none());
        assert!(tail_risk(&[f64::MAX], 1., 7200.).is_none());
        assert_eq!(tail_risk(&[0.], 1., 1.).unwrap().reserve_pct, 0.);
        assert_eq!(tail_risk(&[0.], 0., 1.).unwrap().exhaustion_probability, 1.);
    }

    #[test]
    fn risk_rises_as_budget_shrinks_and_expires_at_reset() {
        let mut rates = [1.; 40];
        rates[0] = 8.;
        rates[1] = 4.;
        let risk = |budget| tail_risk(&rates, budget, 1800.).unwrap();
        assert_eq!(
            risk(10.),
            TailRisk {
                exhaustion_probability: 0.,
                reserve_pct: 3.
            }
        );
        assert_eq!(
            risk(2.),
            TailRisk {
                exhaustion_probability: 0.05,
                reserve_pct: 2.
            }
        );
        assert_eq!(risk(0.5).exhaustion_probability, 1.);
        assert!(tail_risk(&rates, 10., 0.).is_none());
    }

    #[test]
    fn warmup_spike_recovery_are_relative() {
        for ms in [1., 1000.] {
            let mut tracker = RelativeEwmaRtt::default();
            for bad in [0., -1., f64::NAN, f64::INFINITY] {
                assert_eq!(tracker.observe(bad), None);
            }
            for _ in 1..WARMUP_SAMPLES {
                assert_eq!(tracker.observe(ms), None);
            }
            assert_eq!(tracker.observe(ms).unwrap().inflation_ratio, 1.);
            assert!(tracker.observe(ms * 4.).unwrap().congested);
            assert!(tracker.observe(f64::NAN).is_none());
            for _ in 0..WARMUP_SAMPLES {
                tracker.observe(ms);
            }
            assert!(!tracker.observe(ms).unwrap().congested);
        }
    }

    #[test]
    fn quant_risk_request_enforces_authority_separately_from_capability() {
        use EffortAuthorization::FounderOverride;
        for level in ["persistent", "ultra"] {
            let catalog = [level.to_string()];
            assert!(effort_allowed_with_catalog(ASTRA, level, &catalog));
            assert!(
                build_request_with_catalog(Provider::Codex, ASTRA, Some(level), &catalog, "test")
                    .is_err()
            );
            let build = |provider, model| {
                build_authorized_request(
                    provider,
                    model,
                    Some(level),
                    &catalog,
                    "test",
                    Some(FounderOverride),
                )
            };
            assert!(build(Provider::Codex, ASTRA).is_ok());
            assert!(build(Provider::Codex, "gpt-6-luna").is_err());
            assert!(build(Provider::Codex, "gemini-4-neon").is_err());
            assert!(build(Provider::Claude, ASTRA).is_err());
            assert!(build_claude_resume_request(ASTRA, Some(level), None, Some("test")).is_err());
            assert!(
                build_request_with_catalog(
                    Provider::Agy,
                    &format!("gemini-4-neon-{level}"),
                    None,
                    &[],
                    "test"
                )
                .is_err()
            );
        }
        assert!(
            build_request_with_catalog(Provider::Codex, ASTRA, Some("medium"), &[], "test").is_ok()
        );
    }

    #[test]
    fn verified_burn_needs_two_safe_fresh_meters_and_active_window() {
        let profiles = json!({"codex":{"pre_reset_burn_window_mins":60}});
        let now = 100000.;
        for level in ["ultra", "persistent"] {
            let allowed = |usage, reset, observed, rates: &[f64]| {
                let auth = EffortAuthorization::VerifiedPreReset {
                    profiles: &profiles,
                    now_s: now,
                    five_hour: BurnMeter {
                        used_pct: 10.,
                        observed_s: now,
                        reset_s: now + 7200.,
                        rates_pct_per_hour: &[1.],
                    },
                    weekly: BurnMeter {
                        used_pct: usage,
                        observed_s: observed,
                        reset_s: reset,
                        rates_pct_per_hour: rates,
                    },
                };
                build_authorized_request(
                    Provider::Codex,
                    ASTRA,
                    Some(level),
                    &[],
                    "test",
                    Some(auth),
                )
                .is_ok()
            };
            let reset = now + 3600.;
            assert!(allowed(80., reset, now, &[4.]));
            assert!(!allowed(80., reset, now, &[1., 5.]));
            assert!(!allowed(85., reset, now, &[0.]));
            assert!(!allowed(80., reset, now, &[]));
            assert!(!allowed(80., reset, now, &[f64::NAN]));
            assert!(!allowed(80., reset + 1., now, &[1.]));
            assert!(!allowed(80., now, now, &[1.]));
            assert!(!allowed(80., reset, now - 3600., &[1.]));
        }
    }
}
