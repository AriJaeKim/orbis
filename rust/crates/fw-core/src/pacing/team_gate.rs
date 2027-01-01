//! Dispatch policy shared by the hook and the MCP team gate.

use super::QUOTA_EXHAUSTED_PCT;
use serde_json::Value;
use std::collections::BTreeMap;

/// Worker models in step-down order for both gate frontends.
pub fn default_worker_tiers() -> BTreeMap<String, Vec<String>> {
    BTreeMap::from([
        ("anthropic".into(), ["claude-opus-5-6", "claude-sonnet-5-6", "claude-haiku-5-5"]),
        ("openai".into(), ["gpt-6.2-sol", "gpt-6.1-terra", "gpt-6-luna"]),
        ("gemini".into(), ["gemini-4-neon", "gemini-4-hydrogen", "gemini-4-carbon"]),
    ].map(|(provider, tiers)| (provider, Vec::from(tiers.map(String::from)))))
}

pub const DEFAULT_HOLD_AT_PCT: f64 = 99.0;
pub const MAX_THROTTLE_EVENTS: usize = 512;
pub const MAX_RATE_LIMIT: u64 = 1_000_000_000;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RateLimits {
    pub requests: Option<u64>,
    pub tokens: Option<u64>,
}

impl RateLimits {
    pub fn is_empty(&self) -> bool {
        self.requests.is_none() && self.tokens.is_none()
    }

    /// Only omission disables limits. A supplied value must specify at least one bound.
    pub fn parse(value: Option<&Value>) -> Result<Self, &'static str> {
        const INVALID: &str = "pool_rate_limits_invalid";
        let Some(value) = value else {
            return Ok(Self::default());
        };
        let limits = value.as_object().filter(|v| !v.is_empty()).ok_or(INVALID)?;
        let mut parsed = Self::default();
        for (key, value) in limits {
            let (slot, max) = match key.as_str() {
                "requests" => (&mut parsed.requests, MAX_THROTTLE_EVENTS as u64),
                "tokens" => (&mut parsed.tokens, MAX_RATE_LIMIT),
                _ => return Err(INVALID),
            };
            let n = value
                .as_u64()
                .filter(|n| (1..=max).contains(n))
                .ok_or(INVALID)?;
            *slot = Some(n);
        }
        Ok(parsed)
    }
}

#[derive(Debug, Clone)]
pub struct MeterDecision {
    pub state: &'static str,
    pub reason: &'static str,
    pub gap_pts: Option<f64>,
    pub usage_percent: Option<f64>,
    pub elapsed_pct: Option<f64>,
    pub burn_mode: bool,
}

/// Callers supply only fresh, known readings from the shared pace projection.
/// A manual burn cannot exceed the reserve. A verified pre-reset burn may use
/// the default reserve, but must still respect a custom cap.
pub fn evaluate_meter(
    usage_percent: Option<f64>,
    gap_pts: Option<f64>,
    elapsed_pct: Option<f64>,
    hold_at: f64,
    manual_burn: bool,
    auto_burn: bool,
) -> MeterDecision {
    let burn_mode = manual_burn || auto_burn;
    let (Some(used), Some(gap), Some(elapsed), true) = (
        usage_percent.filter(|u| (0.0..=QUOTA_EXHAUSTED_PCT).contains(u)),
        gap_pts.filter(|g| g.is_finite()),
        elapsed_pct.filter(|e| (0.0..=100.0).contains(e)),
        hold_at.is_finite(),
    ) else {
        return MeterDecision {
            state: "hold",
            reason: "unknown",
            gap_pts: None,
            usage_percent: None,
            elapsed_pct: None,
            burn_mode,
        };
    };
    let cap = if auto_burn && hold_at == DEFAULT_HOLD_AT_PCT {
        QUOTA_EXHAUSTED_PCT
    } else if manual_burn && !auto_burn {
        hold_at.min(DEFAULT_HOLD_AT_PCT)
    } else {
        hold_at
    };
    let (state, reason) = if used >= cap {
        ("hold", "at_cap")
    } else if gap > 0.0 && !burn_mode {
        ("hold", "over_pace")
    } else {
        ("open", "at_or_under_pace")
    };
    MeterDecision {
        state,
        reason,
        gap_pts: Some(gap),
        usage_percent: Some(used),
        elapsed_pct: Some(elapsed),
        burn_mode,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pacing::meter_pace;
    use serde_json::json;

    #[test]
    fn decimal_boundaries_use_the_binary_value_without_scaling_twice() {
        // 459 seconds of a five-hour window is 2.55%, just below the decimal tie in f64.
        for (elapsed_s, used, elapsed, gap, state) in [
            (459., 2.55, 2.5, 0.0, "open"),
            (459., 2.56, 2.5, 0.1, "hold"),
            (460., 2.56, 2.6, 0.0, "open"),
            (0., 0.049, 0.0, 0.0, "open"),
            (0., 0.05, 0.0, 0.1, "hold"),
        ] {
            let pace = meter_pace(used, elapsed_s, 18000., 300., elapsed_s);
            let decision = evaluate_meter(
                Some(used),
                pace.gap_pts,
                pace.elapsed_pct,
                99.,
                false,
                false,
            );
            assert_eq!(decision.elapsed_pct, Some(elapsed));
            assert_eq!(decision.gap_pts, Some(gap));
            assert_eq!(decision.state, state);
        }
    }

    #[test]
    fn small_negative_pace_gap_serializes_and_sorts_as_positive_zero() {
        let pace = meter_pace(2.49, 459., 18000., 300., 459.);
        assert_eq!(pace.level, "on");
        let gap = pace.gap_pts.unwrap();
        assert!(gap.total_cmp(&0.0).is_eq());
        assert_eq!(serde_json::to_string(&gap).unwrap(), "0.0");
    }

    #[test]
    fn non_finite_thresholds_hold_even_during_burn() {
        for threshold in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            for (manual, auto) in [(false, false), (true, false), (false, true), (true, true)] {
                let decision = evaluate_meter(Some(1.), Some(0.), Some(1.), threshold, manual, auto);
                assert_eq!(decision.state, "hold");
                assert_eq!(decision.reason, "unknown");
                assert!(decision.gap_pts.is_none());
            }
        }
    }

    #[test]
    fn cap_is_inclusive_and_burn_never_bypasses_missing_evidence() {
        let decide = |used, cap, manual, auto| {
            evaluate_meter(used, Some(0.), Some(99.), cap, manual, auto).reason
        };
        assert_eq!(
            decide(Some(98.949), 98.95, false, false),
            "at_or_under_pace"
        );
        assert_eq!(decide(Some(98.95), 98.95, false, false), "at_cap");
        assert_eq!(decide(Some(99.5), 100., true, false), "at_cap");
        assert_eq!(decide(Some(99.5), 99., false, true), "at_or_under_pace");
        assert_eq!(decide(Some(99.5), 98., false, true), "at_cap");
        assert_eq!(decide(None, 99., true, true), "unknown");
    }

    #[test]
    fn pool_limits_require_a_nonempty_object_of_bounded_integers() {
        assert!(RateLimits::parse(None).unwrap().is_empty());
        for value in [
            json!(null),
            json!({}),
            json!([]),
            json!({"requests": 0}),
            json!({"requests": 513}),
            json!({"tokens": 1000000001}),
            json!({"requests": 1.0}),
            json!({"tokens": true}),
            json!({"tokens": "2"}),
            json!({"requests": 1, "extra": 2}),
        ] {
            assert_eq!(
                RateLimits::parse(Some(&value)),
                Err("pool_rate_limits_invalid"),
                "{value}"
            );
        }
        assert_eq!(
            RateLimits::parse(Some(&json!({"requests": 512, "tokens": 1000000000}))).unwrap(),
            RateLimits {
                requests: Some(512),
                tokens: Some(1000000000)
            }
        );
    }
}
