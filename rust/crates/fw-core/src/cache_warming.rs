//! Expected-savings policy for refreshing a live prompt cache.
//!
//! Portions derived from `earendil-works/pi` (MIT), `packages/ai/src/cache-warming.ts`.
//! Copyright (c) 2026 Earendil Inc. See NOTICE.

#![forbid(unsafe_code)]

use std::time::Duration;

pub mod divergence;
pub mod usage_anchor;

pub const FIVE_MINUTE_TTL: Duration = Duration::from_secs(300);
pub const ONE_HOUR_TTL: Duration = Duration::from_secs(3_600);
const REFRESH_AT_TTL_PERCENT: u32 = 90;
const FULL_TTL_PERCENT: u32 = 100;
const MIN_REFRESH_MARGIN: Duration = Duration::from_secs(10);
// Above this bound f64 can round an input to a different integer token count.
const MAX_EXACT_TOKEN_COUNT: u64 = 1 << f64::MANTISSA_DIGITS;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheTtl {
    FiveMinutes,
    OneHour,
}

impl CacheTtl {
    /// Accept only provider lifetimes with a corresponding refresh and pricing policy.
    pub fn from_secs(seconds: u64) -> Option<Self> {
        [Self::FiveMinutes, Self::OneHour]
            .into_iter()
            .find(|ttl| ttl.duration().as_secs() == seconds)
    }

    pub fn duration(self) -> Duration {
        match self {
            Self::FiveMinutes => FIVE_MINUTE_TTL,
            Self::OneHour => ONE_HOUR_TTL,
        }
    }

    pub fn refresh_after(self) -> Duration {
        let ttl = self.duration();
        (ttl * REFRESH_AT_TTL_PERCENT / FULL_TTL_PERCENT).min(ttl - MIN_REFRESH_MARGIN)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissBilling {
    UncachedInput,
    CacheWrite,
}

/// Quoted rates in USD per token. Missing cache prices must stay absent, even
/// when usage reporting could estimate them from the uncached rate.
#[derive(Debug, Default, Clone, Copy)]
pub struct CacheWarmingPrices {
    pub input_usd_per_token: Option<f64>,
    pub cache_read_usd_per_token: Option<f64>,
    pub cache_write_5m_usd_per_token: Option<f64>,
    pub cache_write_1h_usd_per_token: Option<f64>,
    pub output_usd_per_token: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThinkingMode {
    Disabled,
    Adaptive,
    Budgeted { budget_tokens: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnthropicThinking<'a> {
    pub mode: ThinkingMode,
    /// None means the actual request omitted effort. Use an unknown settings
    /// snapshot below if the host does not know which effort was sent.
    pub effort: Option<&'a str>,
}

#[derive(Debug, Clone, Copy)]
pub enum PrefixReplay<'a> {
    OtherProvider,
    Anthropic {
        cached: Option<AnthropicThinking<'a>>,
        refresh: Option<AnthropicThinking<'a>>,
    },
}

#[derive(Debug, Clone, Copy)]
pub struct WarmInput<'a> {
    pub cached_prefix_tokens: Option<u64>,
    pub prices: CacheWarmingPrices,
    pub miss_billing: MissBilling,
    /// Time since the start of the last request known to refresh this prefix.
    pub idle_elapsed: Duration,
    pub ttl: CacheTtl,
    /// Probability of a next turn in the window added by refreshing now:
    /// after the existing expiry and before the refreshed expiry.
    pub next_turn_probability: Option<f64>,
    /// Estimated billed output, including any thinking the refresh can produce.
    /// Use Some(0) for a request known to generate no output.
    pub refresh_output_tokens: Option<u64>,
    pub prefix_replay: PrefixReplay<'a>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WarmDecision {
    Warm {
        expected_net_savings_usd: f64,
        warm_cost_usd: f64,
        avoided_repopulate_cost_usd: f64,
        reason: &'static str,
    },
    Skip {
        reason: &'static str,
    },
    Unknown {
        reason: &'static str,
    },
}

pub fn evaluate_cache_warming(input: WarmInput<'_>) -> WarmDecision {
    let Some(prefix_tokens) = input
        .cached_prefix_tokens
        .filter(|&n| n <= MAX_EXACT_TOKEN_COUNT)
    else {
        return WarmDecision::Unknown {
            reason: "cached prefix token count is missing or out of range",
        };
    };
    let Some(probability) = input
        .next_turn_probability
        .filter(|p| (0.0..=1.0).contains(p))
    else {
        return WarmDecision::Unknown {
            reason: "next-turn probability is missing or out of range",
        };
    };
    let Some(output_tokens) = input
        .refresh_output_tokens
        .filter(|&n| n <= MAX_EXACT_TOKEN_COUNT)
    else {
        return WarmDecision::Unknown {
            reason: "refresh output token count is missing or out of range",
        };
    };
    let Some(uncached_rate) = valid_rate(input.prices.input_usd_per_token) else {
        return WarmDecision::Unknown {
            reason: "uncached input rate is missing or invalid",
        };
    };
    let Some(read_rate) = valid_rate(input.prices.cache_read_usd_per_token) else {
        return WarmDecision::Unknown {
            reason: "cache read rate is missing or invalid",
        };
    };
    let repopulate_rate = match (input.miss_billing, input.ttl) {
        (MissBilling::UncachedInput, _) => Some(uncached_rate),
        (MissBilling::CacheWrite, CacheTtl::FiveMinutes) => {
            input.prices.cache_write_5m_usd_per_token
        }
        (MissBilling::CacheWrite, CacheTtl::OneHour) => input.prices.cache_write_1h_usd_per_token,
    };
    let Some(repopulate_rate) = valid_rate(repopulate_rate) else {
        return WarmDecision::Unknown {
            reason: "cache write rate for this TTL is missing or invalid",
        };
    };
    let output_cost_usd = if output_tokens == 0 {
        0.0
    } else {
        let Some(output_rate) = valid_rate(input.prices.output_usd_per_token) else {
            return WarmDecision::Unknown {
                reason: "refresh output rate is missing or invalid",
            };
        };
        output_tokens as f64 * output_rate
    };

    if let PrefixReplay::Anthropic { cached, refresh } = input.prefix_replay {
        match (cached, refresh) {
            (Some(cached), Some(refresh)) if cached == refresh => {}
            (Some(_), Some(_)) => {
                return WarmDecision::Skip {
                    reason: "Anthropic thinking settings would invalidate the cached prefix",
                };
            }
            _ => {
                return WarmDecision::Unknown {
                    reason: "Anthropic thinking settings are unknown",
                };
            }
        }
    }
    if prefix_tokens == 0 {
        return WarmDecision::Skip {
            reason: "the cached prefix is empty",
        };
    }
    if input.idle_elapsed >= input.ttl.duration() {
        return WarmDecision::Skip {
            reason: "the cached prefix has expired",
        };
    }
    if input.idle_elapsed < input.ttl.refresh_after() {
        return WarmDecision::Skip {
            reason: "the cache is not due for a refresh",
        };
    }

    let warm_cost_usd = prefix_tokens as f64 * read_rate + output_cost_usd;
    let avoided_repopulate_cost_usd = prefix_tokens as f64 * (repopulate_rate - read_rate);
    let expected_net_savings_usd = probability * avoided_repopulate_cost_usd - warm_cost_usd;
    if !expected_net_savings_usd.is_finite() {
        return WarmDecision::Unknown {
            reason: "refresh economics exceed the supported numeric range",
        };
    }
    if expected_net_savings_usd <= 0.0 {
        return WarmDecision::Skip {
            reason: "expected savings do not exceed the refresh cost",
        };
    }
    WarmDecision::Warm {
        expected_net_savings_usd,
        warm_cost_usd,
        avoided_repopulate_cost_usd,
        reason: "expected savings exceed the refresh cost before expiry",
    }
}

fn valid_rate(rate: Option<f64>) -> Option<f64> {
    rate.filter(|&rate| rate.is_finite() && rate >= 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage_pricing::{Overrides, PriceOverride, RateTable, Speed, Usage, price_usage};
    use serde_json::json;

    fn timely_quote() -> WarmInput<'static> {
        WarmInput {
            cached_prefix_tokens: Some(100_000),
            prices: CacheWarmingPrices {
                input_usd_per_token: Some(0.000_003),
                cache_read_usd_per_token: Some(0.000_000_3),
                cache_write_5m_usd_per_token: Some(0.000_003_75),
                cache_write_1h_usd_per_token: Some(0.000_006),
                output_usd_per_token: Some(0.000_015),
            },
            miss_billing: MissBilling::CacheWrite,
            idle_elapsed: CacheTtl::FiveMinutes.refresh_after(),
            ttl: CacheTtl::FiveMinutes,
            next_turn_probability: Some(0.5),
            refresh_output_tokens: Some(1),
            prefix_replay: PrefixReplay::OtherProvider,
        }
    }

    fn near(actual: f64, expected: f64) {
        const USD_TOLERANCE: f64 = 0.000_000_001;
        assert!(
            (actual - expected).abs() < USD_TOLERANCE,
            "{actual} != {expected}"
        );
    }

    #[test]
    fn computes_refresh_cost_and_expected_savings() {
        let WarmDecision::Warm {
            expected_net_savings_usd,
            warm_cost_usd,
            avoided_repopulate_cost_usd,
            ..
        } = evaluate_cache_warming(timely_quote())
        else {
            panic!("expected a profitable refresh");
        };
        near(warm_cost_usd, 0.030_015);
        near(avoided_repopulate_cost_usd, 0.345);
        near(expected_net_savings_usd, 0.142_485);
    }

    #[test]
    fn uses_the_chosen_miss_billing_and_ttl() {
        let mut quote = timely_quote();
        quote.ttl = CacheTtl::OneHour;
        quote.idle_elapsed = quote.ttl.refresh_after();
        quote.refresh_output_tokens = Some(0);
        quote.prices.output_usd_per_token = None;

        let avoided_cost = |quote| match evaluate_cache_warming(quote) {
            WarmDecision::Warm {
                avoided_repopulate_cost_usd,
                ..
            } => avoided_repopulate_cost_usd,
            other => panic!("expected warm, got {other:?}"),
        };
        near(avoided_cost(quote), 0.57);
        quote.prices.cache_write_1h_usd_per_token = None;
        assert!(matches!(
            evaluate_cache_warming(quote),
            WarmDecision::Unknown { .. }
        ));
        quote.miss_billing = MissBilling::UncachedInput;
        near(avoided_cost(quote), 0.27);
    }

    #[test]
    fn warms_only_in_the_refresh_window() {
        let tick = Duration::from_nanos(1);
        for ttl in [CacheTtl::FiveMinutes, CacheTtl::OneHour] {
            let mut quote = timely_quote();
            quote.ttl = ttl;
            for (elapsed, should_warm) in [
                (ttl.refresh_after() - tick, false),
                (ttl.refresh_after(), true),
                (ttl.duration() - tick, true),
                (ttl.duration(), false),
                (ttl.duration() + tick, false),
            ] {
                quote.idle_elapsed = elapsed;
                let decision = evaluate_cache_warming(quote);
                assert_eq!(
                    matches!(decision, WarmDecision::Warm { .. }),
                    should_warm,
                    "{decision:?}"
                );
            }
        }
    }

    #[test]
    fn low_probability_and_known_empty_prefix_skip() {
        let mut quote = timely_quote();
        quote.next_turn_probability = Some(0.0);
        assert!(matches!(
            evaluate_cache_warming(quote),
            WarmDecision::Skip { .. }
        ));
        quote.next_turn_probability = Some(1.0);
        quote.cached_prefix_tokens = Some(0);
        assert!(matches!(
            evaluate_cache_warming(quote),
            WarmDecision::Skip { .. }
        ));
    }

    #[test]
    fn invalid_quantities_and_rates_are_unknown() {
        let valid = timely_quote();
        for probability in [
            None,
            Some(f64::NAN),
            Some(f64::INFINITY),
            Some(-0.1),
            Some(1.1),
        ] {
            let quote = WarmInput {
                next_turn_probability: probability,
                ..valid
            };
            assert!(matches!(
                evaluate_cache_warming(quote),
                WarmDecision::Unknown { .. }
            ));
        }
        for tokens in [None, Some(MAX_EXACT_TOKEN_COUNT + 1)] {
            for quote in [
                WarmInput {
                    cached_prefix_tokens: tokens,
                    ..valid
                },
                WarmInput {
                    refresh_output_tokens: tokens,
                    ..valid
                },
            ] {
                assert!(matches!(
                    evaluate_cache_warming(quote),
                    WarmDecision::Unknown { .. }
                ));
            }
        }
        for invalid in [None, Some(f64::NAN), Some(f64::NEG_INFINITY), Some(-0.1)] {
            let prices = valid.prices;
            for prices in [
                CacheWarmingPrices {
                    input_usd_per_token: invalid,
                    ..prices
                },
                CacheWarmingPrices {
                    cache_read_usd_per_token: invalid,
                    ..prices
                },
                CacheWarmingPrices {
                    cache_write_5m_usd_per_token: invalid,
                    ..prices
                },
                CacheWarmingPrices {
                    output_usd_per_token: invalid,
                    ..prices
                },
            ] {
                let quote = WarmInput { prices, ..valid };
                assert!(matches!(
                    evaluate_cache_warming(quote),
                    WarmDecision::Unknown { .. }
                ));
            }
        }
        let prices = CacheWarmingPrices {
            cache_write_5m_usd_per_token: Some(f64::MAX),
            ..valid.prices
        };
        assert!(matches!(
            evaluate_cache_warming(WarmInput { prices, ..valid }),
            WarmDecision::Unknown { .. }
        ));
    }

    #[test]
    fn anthropic_replay_requires_compatible_known_thinking_settings() {
        let adaptive = AnthropicThinking {
            mode: ThinkingMode::Adaptive,
            effort: Some("low"),
        };
        let budgeted = AnthropicThinking {
            mode: ThinkingMode::Budgeted {
                budget_tokens: 4_096,
            },
            effort: None,
        };
        let decision = |cached, refresh| {
            evaluate_cache_warming(WarmInput {
                prefix_replay: PrefixReplay::Anthropic { cached, refresh },
                ..timely_quote()
            })
        };
        assert!(matches!(
            decision(Some(adaptive), Some(adaptive)),
            WarmDecision::Warm { .. }
        ));
        for (cached, refresh) in [
            (
                adaptive,
                AnthropicThinking {
                    effort: Some("high"),
                    ..adaptive
                },
            ),
            (adaptive, budgeted),
            (
                budgeted,
                AnthropicThinking {
                    mode: ThinkingMode::Budgeted {
                        budget_tokens: 2_048,
                    },
                    ..budgeted
                },
            ),
        ] {
            assert!(matches!(
                decision(Some(cached), Some(refresh)),
                WarmDecision::Skip { .. }
            ));
        }
        assert!(matches!(
            decision(Some(adaptive), None),
            WarmDecision::Unknown { .. }
        ));
    }

    #[test]
    fn rate_table_uses_provider_tier_speed_and_model_override() {
        let table = RateTable::parse(&json!({
            "anthropic/test-model": {
                "input_cost_per_token": 3e-6,
                "output_cost_per_token": 15e-6,
                "cache_read_input_token_cost": 3e-7,
                "cache_creation_input_token_cost": 3.75e-6,
                "cache_creation_input_token_cost_above_1hr": 6e-6,
                "input_cost_per_token_above_100k_tokens": 6e-6,
                "provider_specific_entry": {"fast": 2.0}
            }
        }));
        let usage = Usage {
            model: "display-name",
            rate_model: Some("test-model"),
            cached_input: 200_000,
            model_calls: 1,
            speed: Speed::Fast,
            ..Usage::default()
        };
        let prices = table.cache_warming_prices(&usage, None).unwrap();
        near(prices.cache_read_usd_per_token.unwrap(), 1.2e-6);
        near(prices.cache_write_1h_usd_per_token.unwrap(), 24e-6);
        let mut overrides = Overrides::default();
        overrides.insert(
            "display-name",
            PriceOverride {
                input_per_million: 2.0,
                output_per_million: 10.0,
                cache_read_per_million: Some(0.5),
                cache_write_per_million: Some(3.0),
            },
        );
        let prices = table
            .cache_warming_prices(&usage, Some(&overrides))
            .unwrap();
        near(prices.cache_read_usd_per_token.unwrap(), 0.5e-6);
        near(prices.cache_write_5m_usd_per_token.unwrap(), 3e-6);
        assert_eq!(prices.cache_write_1h_usd_per_token, None);
    }

    #[test]
    fn accounting_fallbacks_and_alias_merge_do_not_invent_a_warming_quote() {
        let table = RateTable::parse(&json!({
            "openai/shared-name": {
                "input_cost_per_token": 3e-6, "output_cost_per_token": 15e-6,
                "cache_read_input_token_cost": 3e-6
            },
            "anthropic/shared-name": {
                "input_cost_per_token": 3e-6, "output_cost_per_token": 15e-6
            }
        }));
        let usage = Usage {
            model: "shared-name",
            cached_input: 100_000,
            ..Usage::default()
        };
        let prices = table.cache_warming_prices(&usage, None).unwrap();
        assert_eq!(prices.cache_read_usd_per_token, None);
        assert_eq!(prices.cache_write_5m_usd_per_token, None);
        assert!(matches!(
            evaluate_cache_warming(WarmInput {
                prices,
                ..timely_quote()
            }),
            WarmDecision::Unknown { .. }
        ));
        near(price_usage(&table, &usage, None).unwrap().cost_usd, 0.3);
        assert!(
            table
                .cache_warming_prices(
                    &Usage {
                        model: "unknown-model",
                        ..usage
                    },
                    None
                )
                .is_none()
        );
    }
}
