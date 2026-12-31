//! Bounded cache-warming quotes. Never retain or replay prompt content.
//! One explicit target and at most one observed prefix per daemon. The operator
//! supplies rates, probability and output estimate. Never infer those from quota.
use crate::{
    provider_ingest,
    toggles::{ToggleError, ToggleState},
};
use fw_core::cache_warming::{
    CacheTtl, CacheWarmingPrices, MissBilling, PrefixReplay, WarmDecision, WarmInput,
    evaluate_cache_warming,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{sync::Mutex, time::Instant};

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct Quote {
    pub provider: String,
    pub model: String,
    /// Active provider cache lifetime. Existing quotes assume five minutes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_ttl_secs: Option<u64>,
    pub next_turn_probability: f64,
    pub refresh_output_tokens: u64,
    pub input_usd_per_token: f64,
    pub cache_read_usd_per_token: f64,
    pub output_usd_per_token: f64,
}

impl Quote {
    fn ttl(&self) -> Option<CacheTtl> {
        match self.cache_ttl_secs {
            Some(seconds) => CacheTtl::from_secs(seconds),
            None => Some(CacheTtl::FiveMinutes),
        }
    }

    pub(crate) fn validate(&self) -> Result<(), ToggleError> {
        if provider_ingest::validate_custom_provider_id(&self.provider).is_err()
            || provider_ingest::validate_model_id(&self.model).is_err()
            || self.ttl().is_none()
            || !(0.0..=1.0).contains(&self.next_turn_probability)
            || [
                self.input_usd_per_token,
                self.cache_read_usd_per_token,
                self.output_usd_per_token,
            ]
            .iter()
            .any(|rate| !rate.is_finite() || *rate < 0.0)
        {
            return Err(ToggleError::InvalidInput("invalid_cache_quote"));
        }
        Ok(())
    }
}

pub(crate) fn armed(state: &ToggleState) -> Option<&Quote> {
    let settings = state.maximize_usage.as_ref()?;
    settings
        .cache_quote
        .as_ref()
        .filter(|_| settings.enabled && settings.modules.cache_batch)
}

struct Observation {
    started: Instant,
    tokens: u64,
    quote: Quote,
}

#[derive(Default)]
pub(crate) struct Monitor(Mutex<Option<Observation>>);

impl Monitor {
    pub(crate) fn observe(&self, started: Instant, quote: &Quote, response: &Value) {
        let Ok(mut slot) = self.0.lock() else { return };
        if slot.as_ref().is_some_and(|last| last.started > started) {
            return;
        }
        let usage = &response["usage"];
        *slot = usage["prompt_tokens_details"]["cached_tokens"]
            .as_u64()
            .filter(|n| {
                usage["prompt_tokens"]
                    .as_u64()
                    .is_some_and(|total| *n <= total)
            })
            .filter(|_| response["model"].as_str() == Some(quote.model.as_str()))
            .map(|tokens| Observation {
                started,
                tokens,
                quote: quote.clone(),
            });
    }

    pub(crate) fn tick(
        &self,
        now: Instant,
        settings: impl FnOnce() -> Option<ToggleState>,
    ) -> Option<Value> {
        let mut slot = self.0.lock().ok()?;
        let observation = slot.as_ref()?;
        let elapsed = now.checked_duration_since(observation.started)?;
        let q = &observation.quote;
        let ttl = q.ttl()?;
        if elapsed >= ttl.duration() {
            *slot = None;
            return None;
        }
        let state = settings();
        if state.as_ref().and_then(armed) != Some(q) || crate::managed::check(&q.provider).is_err()
        {
            *slot = None;
            return None;
        }
        let decision = evaluate_cache_warming(WarmInput {
            cached_prefix_tokens: Some(observation.tokens),
            prices: CacheWarmingPrices {
                input_usd_per_token: Some(q.input_usd_per_token),
                cache_read_usd_per_token: Some(q.cache_read_usd_per_token),
                output_usd_per_token: Some(q.output_usd_per_token),
                ..Default::default()
            },
            miss_billing: MissBilling::UncachedInput,
            idle_elapsed: elapsed,
            ttl,
            next_turn_probability: Some(q.next_turn_probability),
            refresh_output_tokens: Some(q.refresh_output_tokens),
            prefix_replay: PrefixReplay::OtherProvider,
        });
        let mut advice = match decision {
            WarmDecision::Warm {
                expected_net_savings_usd,
                warm_cost_usd,
                ..
            } => json!({
                "decision":"warm", "expected_net_savings_usd":expected_net_savings_usd, "warm_cost_usd":warm_cost_usd
            }),
            WarmDecision::Skip { reason } => json!({"decision":"skip","reason":reason}),
            WarmDecision::Unknown { reason } => json!({"decision":"unknown","reason":reason}),
        };
        advice["provider"] = json!(q.provider);
        advice["model"] = json!(q.model);
        advice["advisory_only"] = json!(true);
        Some(advice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn quote_controls_both_refresh_and_expiry() {
        for (configured, ttl) in [
            (None, CacheTtl::FiveMinutes),
            (
                Some(crate::context_policy::DEFAULT_WARM_CACHE_TTL_SECS),
                CacheTtl::OneHour,
            ),
        ] {
            let mut settings = json!({
                "enabled": true,
                "modules": {"kickoff":false,"glidePath":false,"endBurn":false,"cacheBatch":true,"spillover":false},
                "cache_quote": {
                    "provider":"lab", "model":"tiny", "next_turn_probability":0.9,
                    "refresh_output_tokens":1, "input_usd_per_token":0.00001,
                    "cache_read_usd_per_token":0.000001, "output_usd_per_token":0.00002
                }
            });
            if let Some(seconds) = configured {
                settings["cache_quote"]["cache_ttl_secs"] = json!(seconds);
            }
            let state = ToggleState {
                maximize_usage: Some(serde_json::from_value(settings.clone()).unwrap()),
                ..Default::default()
            };
            let quote = armed(&state).unwrap();
            quote.validate().unwrap();
            assert_eq!(json!(quote), settings["cache_quote"]);
            let monitor = Monitor::default();
            let start = Instant::now();
            monitor.observe(start, quote, &json!({
                "model":"tiny", "usage":{"prompt_tokens":10000,"prompt_tokens_details":{"cached_tokens":9000}}
            }));
            let advice = |elapsed| {
                monitor
                    .tick(start + elapsed, || Some(state.clone()))
                    .unwrap()
            };
            if configured.is_some() {
                assert_eq!(advice(Duration::from_secs(600))["decision"], "skip");
            }
            assert_eq!(
                advice(ttl.refresh_after() - Duration::from_secs(1))["decision"],
                "skip"
            );
            assert_eq!(advice(ttl.refresh_after())["decision"], "warm");
            assert!(
                monitor
                    .tick(start + ttl.duration(), || panic!("expired"))
                    .is_none()
            );
        }
    }
}
