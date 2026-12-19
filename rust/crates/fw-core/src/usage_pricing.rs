//! Offline token pricing from a LiteLLM rate document.
// Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.)
/*
MIT License

Copyright (c) 2026 T3 Tools Inc.

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
*/
#![forbid(unsafe_code)]

use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

use crate::cache_warming::CacheWarmingPrices;

const PER_MILLION: f64 = 1_000_000.0;
const TOKENS_PER_K: u64 = 1_000;
const MAX_THRESHOLD_DIGITS: usize = 7;
const MAKERS: &[&str] = &[
    "anthropic",
    "deepseek",
    "gemini",
    "meta",
    "mistral",
    "openai",
    "xai",
];

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub enum Speed {
    #[default]
    Standard,
    Fast,
    Ultrafast,
}

#[derive(Debug, Default)]
pub struct Usage<'a> {
    pub model: &'a str,
    pub rate_model: Option<&'a str>,
    pub uncached_input: u64,
    pub cached_input: u64,
    /// Total writes, including the subset with a one-hour TTL.
    pub cache_write: u64,
    pub cache_write_1h: u64,
    /// Includes reasoning/thinking tokens.
    pub output: u64,
    pub reasoning: u64,
    pub model_calls: u64,
    pub speed: Speed,
    pub reported_cost_usd: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Rates {
    input: f64,
    output: f64,
    read: f64,
    write: f64,
    hour: f64,
    // Usage accounting keeps its fallbacks. Warming can only spend against
    // cache rates backed by a quote (including known tier/speed scaling).
    quoted_cache: CacheQuotes,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct CacheQuotes {
    read: bool,
    write: bool,
    hour: bool,
}

impl Rates {
    fn parse(
        entry: &Value,
        suffix: &str,
        base: Option<Self>,
        output_fallback: Option<f64>,
    ) -> Option<Self> {
        let field = |name: &str| {
            entry
                .get(format!("{name}{suffix}"))?
                .as_f64()
                .filter(|v| v.is_finite())
        };
        let input = field("input_cost_per_token")?;
        let output = field("output_cost_per_token").or(output_fallback)?;
        let cache =
            |name, base_field: fn(Self) -> f64, quoted: fn(CacheQuotes) -> bool, fallback| {
                if let Some(rate) = field(name) {
                    return (rate, rate >= 0.0);
                }
                let inherited = base.filter(|b| b.input > 0.0);
                let missing = entry.get(format!("{name}{suffix}")).is_none();
                let rate = inherited.map_or(fallback, |b| base_field(b) / b.input * input);
                (
                    rate,
                    missing && inherited.is_some_and(|b| quoted(b.quoted_cache)),
                )
            };
        let (read, read_quoted) =
            cache("cache_read_input_token_cost", |b| b.read, |q| q.read, input);
        let (write, write_quoted) = cache(
            "cache_creation_input_token_cost",
            |b| b.write,
            |q| q.write,
            input,
        );
        let (hour, hour_quoted) = cache(
            "cache_creation_input_token_cost_above_1hr",
            |b| b.hour,
            |q| q.hour,
            write,
        );
        Some(Self {
            input,
            output,
            read,
            write,
            hour,
            quoted_cache: CacheQuotes {
                read: read_quoted,
                write: write_quoted,
                hour: hour_quoted,
            },
        })
    }

    fn scaled(self, by: f64) -> Self {
        Self {
            input: self.input * by,
            output: self.output * by,
            read: self.read * by,
            write: self.write * by,
            hour: self.hour * by,
            quoted_cache: self.quoted_cache,
        }
    }

    fn merge(&mut self, other: Self) -> Option<()> {
        let quoted_cache = self.quoted_cache;
        if *self
            != (Self {
                quoted_cache,
                ..other
            })
        {
            return None;
        }
        self.quoted_cache.read &= other.quoted_cache.read;
        self.quoted_cache.write &= other.quoted_cache.write;
        self.quoted_cache.hour &= other.quoted_cache.hour;
        Some(())
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Speeds {
    standard: Rates,
    fast: Option<Rates>,
    ultrafast: Option<Rates>,
}

impl Speeds {
    fn parse(entry: &Value, suffix: &str, standard: Rates) -> Self {
        let tier = |name| Rates::parse(entry, &format!("{suffix}_{name}"), Some(standard), None);
        let fast = entry["provider_specific_entry"]["fast"]
            .as_f64()
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|m| standard.scaled(m))
            .or_else(|| tier("priority"));
        Self {
            standard,
            fast,
            ultrafast: tier("ultrafast"),
        }
    }

    fn selected(&self, speed: Speed) -> Option<Rates> {
        match speed {
            Speed::Standard => Some(self.standard),
            Speed::Fast => self.fast,
            Speed::Ultrafast => self.ultrafast,
        }
    }

    fn merge(&mut self, other: &Self) -> Option<()> {
        fn fill(a: &mut Option<Rates>, b: Option<Rates>) -> Option<()> {
            if let (Some(a), Some(b)) = (a.as_mut(), b) {
                a.merge(b)?;
            } else {
                *a = a.or(b);
            }
            Some(())
        }
        self.standard.merge(other.standard)?;
        fill(&mut self.fast, other.fast)?;
        fill(&mut self.ultrafast, other.ultrafast)
    }
}

#[derive(Clone, Debug, PartialEq)]
struct ModelRate {
    base: Speeds,
    tiers: BTreeMap<u64, Speeds>,
}

impl ModelRate {
    fn parse(entry: &Value) -> Option<Self> {
        let base = Rates::parse(entry, "", None, None)?;
        let mut tiers = BTreeMap::new();
        for key in entry.as_object()?.keys() {
            let Some(rest) = key.strip_prefix("input_cost_per_token_above_") else {
                continue;
            };
            let rest = rest
                .strip_suffix("_priority")
                .or_else(|| rest.strip_suffix("_ultrafast"))
                .unwrap_or(rest);
            let Some(digits) = rest.strip_suffix("k_tokens") else {
                continue;
            };
            if digits.len() > MAX_THRESHOLD_DIGITS || !digits.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            if let Ok(k) = digits.parse::<u64>() {
                tiers.entry(k * TOKENS_PER_K).or_insert_with(|| {
                    let suffix = format!("_above_{digits}k_tokens");
                    let standard =
                        Rates::parse(entry, &suffix, Some(base), Some(base.output)).unwrap_or(base);
                    Speeds::parse(entry, &suffix, standard)
                });
            }
        }
        Some(Self {
            base: Speeds::parse(entry, "", base),
            tiers,
        })
    }

    fn merge(&mut self, other: &Self) -> Option<()> {
        self.base.merge(&other.base)?;
        if self.tiers.is_empty() {
            self.tiers.clone_from(&other.tiers);
        } else if !other.tiers.is_empty() {
            if self.tiers.len() != other.tiers.len() {
                return None;
            }
            for (threshold, speeds) in &mut self.tiers {
                speeds.merge(other.tiers.get(threshold)?)?;
            }
        }
        Some(())
    }

    fn tier(&self, usage: &Usage<'_>) -> &Speeds {
        let prompt = u128::from(usage.uncached_input)
            + u128::from(usage.cached_input)
            + u128::from(usage.cache_write);
        let calls = u128::from(usage.model_calls.max(1));
        self.tiers
            .iter()
            .rev()
            .find(|(threshold, _)| prompt > u128::from(**threshold) * calls)
            .map(|(_, tier)| tier)
            .unwrap_or(&self.base)
    }

    fn effective_rates(&self, tier: &Speeds, speed: Speed) -> Rates {
        tier.selected(speed)
            .or_else(|| self.base.selected(speed))
            .unwrap_or(tier.standard)
    }
}

#[derive(Default)]
pub struct RateTable(HashMap<String, ModelRate>);

fn priceable(key: &str) -> bool {
    !matches!(
        key.rsplit('/').next().unwrap_or(""),
        "" | "<synthetic>" | "synthetic" | "opus" | "sonnet" | "haiku" | "fable"
    )
}

fn model_key(model: &str) -> String {
    model.trim().split('[').next().unwrap_or("").to_lowercase()
}

impl RateTable {
    pub fn parse(document: &Value) -> Self {
        let mut table = HashMap::new();
        for (name, entry) in document.as_object().into_iter().flatten() {
            let key = name.trim().to_lowercase();
            if !key.is_empty()
                && let Some(rate) = ModelRate::parse(entry)
            {
                table.insert(key, rate);
            }
        }
        let mut aliases = HashMap::<String, (bool, Option<ModelRate>)>::new();
        for (key, rate) in &table {
            let (alias, maker) = if let Some((provider, tail)) = key.split_once('/') {
                (
                    tail.rsplit('/').next().unwrap_or(tail),
                    MAKERS.contains(&provider),
                )
            } else if let Some(alias) = key.strip_prefix("anthropic.") {
                (alias, false)
            } else {
                continue;
            };
            if alias.is_empty() || table.contains_key(alias) {
                continue;
            }
            aliases
                .entry(alias.to_owned())
                .and_modify(|(direct, held)| {
                    if maker && !*direct {
                        *direct = true;
                        *held = Some(rate.clone());
                    } else if maker == *direct
                        && let Some(existing) = held
                        && existing.merge(rate).is_none()
                    {
                        *held = None;
                    }
                })
                .or_insert_with(|| (maker, Some(rate.clone())));
        }
        table.extend(
            aliases
                .into_iter()
                .filter_map(|(alias, (_, rate))| Some((alias, rate?))),
        );
        Self(table)
    }

    fn lookup(&self, model: &str) -> Option<&ModelRate> {
        let key = model_key(model);
        if priceable(&key) {
            self.0.get(&key)
        } else {
            None
        }
    }

    pub fn is_unlisted(&self, model: &str) -> bool {
        let key = model_key(model);
        priceable(&key) && !self.0.contains_key(&key)
    }

    /// Looks up the quote for the same model, prompt tier, and speed used for
    /// usage accounting. `usage` describes the request shape to price.
    pub fn cache_warming_prices(
        &self,
        usage: &Usage<'_>,
        overrides: Option<&Overrides>,
    ) -> Option<CacheWarmingPrices> {
        let rate = self.model_rate(usage, overrides)?;
        let rates = rate.effective_rates(rate.tier(usage), usage.speed);
        Some(CacheWarmingPrices {
            input_usd_per_token: Some(rates.input),
            cache_read_usd_per_token: rates.quoted_cache.read.then_some(rates.read),
            cache_write_5m_usd_per_token: rates.quoted_cache.write.then_some(rates.write),
            cache_write_1h_usd_per_token: rates.quoted_cache.hour.then_some(rates.hour),
            output_usd_per_token: Some(rates.output),
        })
    }

    fn model_rate<'a>(
        &'a self,
        usage: &Usage<'_>,
        overrides: Option<&'a Overrides>,
    ) -> Option<&'a ModelRate> {
        overrides
            .and_then(|o| o.0.get(usage.model.trim()))
            .or_else(|| usage.rate_model.and_then(|m| self.lookup(m)))
            .or_else(|| self.lookup(usage.model))
    }
}

#[derive(Debug)]
pub struct PriceOverride {
    pub input_per_million: f64,
    pub output_per_million: f64,
    pub cache_read_per_million: Option<f64>,
    pub cache_write_per_million: Option<f64>,
}

#[derive(Default)]
pub struct Overrides(HashMap<String, ModelRate>);

impl Overrides {
    pub fn insert(&mut self, model: &str, price: PriceOverride) {
        let write = price
            .cache_write_per_million
            .unwrap_or(price.input_per_million);
        let standard = Rates {
            input: price.input_per_million,
            output: price.output_per_million,
            read: price
                .cache_read_per_million
                .unwrap_or(price.input_per_million),
            write,
            hour: write,
            quoted_cache: CacheQuotes {
                read: price.cache_read_per_million.is_some(),
                write: price.cache_write_per_million.is_some(),
                hour: false,
            },
        }
        .scaled(1.0 / PER_MILLION);
        self.0.insert(
            model.trim().to_owned(),
            ModelRate {
                base: Speeds {
                    standard,
                    fast: None,
                    ultrafast: None,
                },
                tiers: BTreeMap::new(),
            },
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CategoryCost {
    pub input: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    pub output: f64,
}

impl CategoryCost {
    fn calculate(u: &Usage<'_>, r: Rates) -> Self {
        let hour = u.cache_write_1h.min(u.cache_write);
        Self {
            input: u.uncached_input as f64 * r.input,
            cache_read: u.cached_input as f64 * r.read,
            cache_write: (u.cache_write - hour) as f64 * r.write + hour as f64 * r.hour,
            output: u.output as f64 * r.output,
        }
    }

    fn total(self) -> f64 {
        self.input + self.cache_read + self.cache_write + self.output
    }

    fn scaled(self, by: f64) -> Self {
        Self {
            input: self.input * by,
            cache_read: self.cache_read * by,
            cache_write: self.cache_write * by,
            output: self.output * by,
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum CostSource {
    ModelPriced,
    ProviderReported,
}

#[derive(Debug)]
pub struct PricedUsage {
    pub cost_usd: f64,
    pub source: CostSource,
    pub categories: Option<CategoryCost>,
    pub speed_premium_usd: f64,
    pub cache_savings_usd: f64,
}

/// Returns None when neither a model rate nor a finite reported charge is available.
pub fn price_usage(
    table: &RateTable,
    usage: &Usage<'_>,
    overrides: Option<&Overrides>,
) -> Option<PricedUsage> {
    let custom = overrides.and_then(|o| o.0.get(usage.model.trim()));
    let reported = usage
        .reported_cost_usd
        .filter(|v| custom.is_none() && v.is_finite());
    let unsplit = |cost_usd, cache_savings_usd| PricedUsage {
        cost_usd,
        source: CostSource::ProviderReported,
        categories: None,
        speed_premium_usd: 0.0,
        cache_savings_usd,
    };
    let Some(rate) = table.model_rate(usage, overrides) else {
        return reported.map(|cost| unsplit(cost, 0.0));
    };
    let tier = rate.tier(usage);
    let rates = rate.effective_rates(tier, usage.speed);
    let savings = usage.cached_input as f64 * (rates.input - rates.read);
    let categories = CategoryCost::calculate(usage, rates);
    let list = categories.total();
    if let Some(cost) = reported
        && list <= 0.0
    {
        return Some(unsplit(cost, savings));
    }
    let scale = reported.map_or(1.0, |cost| cost / list);
    Some(PricedUsage {
        cost_usd: reported.unwrap_or(list),
        source: if reported.is_some() {
            CostSource::ProviderReported
        } else {
            CostSource::ModelPriced
        },
        categories: Some(categories.scaled(scale)),
        speed_premium_usd: (list - CategoryCost::calculate(usage, tier.standard).total()) * scale,
        cache_savings_usd: savings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const M: u64 = 1_000_000;
    fn usage(model: &str) -> Usage<'_> {
        Usage {
            model,
            uncached_input: M,
            cached_input: M,
            cache_write: M,
            output: M,
            reasoning: M / 2,
            ..Default::default()
        }
    }
    fn close(actual: f64, expected: f64) {
        assert!((actual - expected).abs() < 1e-10, "{actual} != {expected}");
    }
    fn priced(table: &RateTable, usage: &Usage<'_>) -> PricedUsage {
        price_usage(table, usage, None).unwrap()
    }
    fn rate(input: f64) -> Value {
        json!({"input_cost_per_token":input,"output_cost_per_token":input*5.0})
    }

    #[test]
    fn overrides_precede_reported_and_public_prices() {
        let table = RateTable::parse(&json!({"example":rate(1.0)}));
        let mut overrides = Overrides::default();
        overrides.insert(
            " example ",
            PriceOverride {
                input_per_million: 2.0,
                output_per_million: 8.0,
                cache_read_per_million: Some(0.5),
                cache_write_per_million: Some(3.0),
            },
        );
        for reported_cost_usd in [None, Some(99.0)] {
            let u = Usage {
                reported_cost_usd,
                ..usage("example")
            };
            let p = price_usage(&table, &u, Some(&overrides)).unwrap();
            close(p.cost_usd, 13.5);
            close(p.cache_savings_usd, 1.5);
            assert_eq!(p.source, CostSource::ModelPriced);
        }
    }

    #[test]
    fn category_splits_and_premiums_include_reasoning_once() {
        let table = RateTable::parse(
            &json!({"opus-version":{"input_cost_per_token":4e-6,"output_cost_per_token":2e-5,
            "cache_read_input_token_cost":4e-7,"cache_creation_input_token_cost":5e-6,"provider_specific_entry":{"fast":2}}}),
        );
        for (report, scale, source) in [
            (None, 1.0, CostSource::ModelPriced),
            (Some(29.4), 0.5, CostSource::ProviderReported),
        ] {
            let p = priced(
                &table,
                &Usage {
                    speed: Speed::Fast,
                    reported_cost_usd: report,
                    ..usage("opus-version")
                },
            );
            let c = p.categories.unwrap();
            assert_eq!(p.source, source);
            close(p.cost_usd, 58.8 * scale);
            close(p.speed_premium_usd, 29.4 * scale);
            close(c.input, 8.0 * scale);
            close(c.cache_read, 0.8 * scale);
            close(c.cache_write, 10.0 * scale);
            close(c.output, 40.0 * scale);
        }
        let p = priced(
            &table,
            &Usage {
                speed: Speed::Fast,
                reported_cost_usd: Some(29.4),
                ..usage("unknown")
            },
        );
        close(p.cost_usd, 29.4);
        assert!(p.categories.is_none());
        close(p.speed_premium_usd, 0.0);
    }

    #[test]
    fn codex_priority_ultrafast_and_missing_speed() {
        let table = RateTable::parse(
            &json!({"astra":{"input_cost_per_token":1e-5,"output_cost_per_token":5e-5,"cache_read_input_token_cost":1e-6,
            "input_cost_per_token_priority":2e-5,"output_cost_per_token_priority":1e-4,"cache_read_input_token_cost_priority":2e-6,
            "input_cost_per_token_ultrafast":6e-5,"output_cost_per_token_ultrafast":3e-4},"sol":rate(2e-6)}),
        );
        for (model, speed, multiple) in [
            ("astra", Speed::Fast, 2.0),
            ("astra", Speed::Ultrafast, 6.0),
            ("sol", Speed::Ultrafast, 1.0),
        ] {
            let base = priced(&table, &usage(model));
            let p = priced(
                &table,
                &Usage {
                    speed,
                    ..usage(model)
                },
            );
            close(p.cost_usd, base.cost_usd * multiple);
            close(p.cache_savings_usd, base.cache_savings_usd * multiple);
        }
    }

    #[test]
    fn tiers_bill_the_whole_request_and_use_average_prompt_for_aggregate_turns() {
        let table = RateTable::parse(
            &json!({"claude":{"input_cost_per_token":1e-6,"output_cost_per_token":5e-6,
            "cache_read_input_token_cost":1e-7,"cache_creation_input_token_cost":1.25e-6,"input_cost_per_token_above_100k_tokens":2e-6,
            "output_cost_per_token_above_100k_tokens":7.5e-6,"cache_read_input_token_cost_above_100k_tokens":2e-7,"cache_creation_input_token_cost_above_100k_tokens":2.5e-6},
            "sol":{"input_cost_per_token":2e-6,"output_cost_per_token":1e-5,"cache_read_input_token_cost":2e-7,
            "input_cost_per_token_priority":4e-6,"output_cost_per_token_priority":2e-5,"cache_read_input_token_cost_priority":4e-7,
            "input_cost_per_token_above_272k_tokens_priority":8e-6,"output_cost_per_token_above_272k_tokens_priority":3e-5,"cache_read_input_token_cost_above_272k_tokens_priority":8e-7}}),
        );
        let mut u = Usage {
            model: "claude",
            uncached_input: 10_000,
            cached_input: 100_000,
            cache_write: 10_000,
            output: 1_000,
            ..Default::default()
        };
        close(priced(&table, &u).cost_usd, 0.0725);
        u.model_calls = 2;
        close(priced(&table, &u).cost_usd, 0.0375);
        u.model_calls = 1;
        u.cached_input = 80_000;
        close(priced(&table, &u).cost_usd, 0.0355);
        let u = Usage {
            model: "sol",
            speed: Speed::Fast,
            uncached_input: 20_000,
            cached_input: 280_000,
            output: 1_000,
            ..Default::default()
        };
        close(priced(&table, &u).cost_usd, 0.414);
    }

    #[test]
    fn helium_uses_provider_rates_through_the_public_alias() {
        let mut helium = rate(1.5e-6);
        helium["cache_read_input_token_cost"] = json!(0.075e-6);
        let table = RateTable::parse(&json!({"google/gemini-helium": helium}));
        let usage = Usage {
            model: "gemini-helium", uncached_input: 1_000_000,
            cached_input: 1_000_000, output: 1_000, ..Default::default()
        };
        close(priced(&table, &usage).cost_usd, 1.5825);
    }

    #[test]
    fn qualified_and_bracketed_models() {
        let table = RateTable::parse(&json!({"claude-fable-5-1":rate(1e-5)}));
        assert!(table.lookup("claude-fable-5-1").is_some());
        assert_eq!(
            table.lookup(" Claude-Fable-5-1[1m] "),
            table.lookup("claude-fable-5-1")
        );
        assert!(table.lookup("anthropic/Claude-Fable-5-1[1m]").is_none());
    }

    #[test]
    fn reseller_aliases_require_agreement() {
        let t = RateTable::parse(
            &json!({"provider-a/m":rate(1.0),"provider-b/m":rate(1.0),"a/n":rate(1.0),"b/n":rate(2.0)}),
        );
        assert!(t.lookup("m").is_some());
        assert_eq!(t.lookup("m"), t.lookup("provider-a/m"));
        assert!(t.lookup("n").is_none());
    }

    #[test]
    fn direct_provider_wins_in_either_order() {
        let maker = json!({"input_cost_per_token":2e-6,"output_cost_per_token":1e-5,"cache_read_input_token_cost":1e-7});
        for doc in [
            json!({"kyma/g":rate(5.4e-6),"gemini/g":maker,"vertex_ai/g":maker}),
            json!({"gemini/g":maker,"vertex_ai/g":maker,"kyma/g":rate(5.4e-6)}),
        ] {
            let t = RateTable::parse(&doc);
            close(priced(&t, &usage("g")).cost_usd, 14.1);
            assert_eq!(t.lookup("g"), t.lookup("gemini/g"));
        }
    }

    #[test]
    fn hour_writes_clamp_and_fall_back_to_five_minute_rate() {
        let t = RateTable::parse(
            &json!({"both":{"input_cost_per_token":1,"output_cost_per_token":1,"cache_creation_input_token_cost":3,"cache_creation_input_token_cost_above_1hr":5},
            "short":{"input_cost_per_token":1,"output_cost_per_token":1,"cache_creation_input_token_cost":3}}),
        );
        for (model, hour, cost) in [("both", 2, 16.0), ("both", 7, 20.0), ("short", 3, 12.0)] {
            close(
                priced(
                    &t,
                    &Usage {
                        model,
                        cache_write: 4,
                        cache_write_1h: hour,
                        ..Default::default()
                    },
                )
                .cost_usd,
                cost,
            );
        }
    }

    #[test]
    fn unknown_is_distinct_from_free_and_reported_zero() {
        let t = RateTable::parse(
            &json!({"incomplete":{"input_cost_per_token":0},"free":rate(0.0),"opus":rate(1.0)}),
        );
        for model in ["incomplete", "new", "opus", "<synthetic>"] {
            assert!(
                price_usage(
                    &t,
                    &Usage {
                        reported_cost_usd: Some(f64::NAN),
                        ..usage(model)
                    },
                    None
                )
                .is_none()
            );
        }
        assert!(t.is_unlisted("new"));
        assert!(!t.is_unlisted("opus"));
        close(
            priced(
                &t,
                &Usage {
                    rate_model: Some("free"),
                    ..usage("new")
                },
            )
            .cost_usd,
            0.0,
        );
        let p = priced(
            &t,
            &Usage {
                reported_cost_usd: Some(0.0),
                ..usage("new")
            },
        );
        close(p.cost_usd, 0.0);
        assert_eq!(p.source, CostSource::ProviderReported);
    }
}
