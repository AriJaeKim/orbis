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

    /// Resolves the prompt-size tier for `usage`, returning `None` when a tiered
    /// model is given combined multi-call or unknown-call-count totals above the
    /// lowest threshold (cross-call tier assignment is ambiguous).
    fn resolve_tier(&self, usage: &Usage<'_>) -> Option<&Speeds> {
        let Some((&first_threshold, _)) = self.tiers.first_key_value() else {
            return Some(&self.base);
        };
        let prompt = u128::from(usage.uncached_input)
            + u128::from(usage.cached_input)
            + u128::from(usage.cache_write);
        if prompt <= u128::from(first_threshold) {
            return Some(&self.base);
        }
        if usage.model_calls == 1 {
            return Some(
                self.tiers
                    .iter()
                    .rev()
                    .find(|(threshold, _)| prompt > u128::from(**threshold))
                    .map(|(_, tier)| tier)
                    .unwrap_or(&self.base),
            );
        }
        None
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
        let rates = rate.effective_rates(rate.resolve_tier(usage)?, usage.speed);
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
    let Some(tier) = rate.resolve_tier(usage) else {
        // Never invent tier-dependent splits, speed premiums, or savings when
        // combined totals could span multiple prompt-size tiers.
        return reported.map(|cost| unsplit(cost, 0.0));
    };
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

/// Nano-USD in one USD.
pub const NANO_USD_PER_USD: f64 = 1e9;
/// Largest magnitude accepted from a float, about 1.2e18 nano-USD (1.2 billion USD).
const MAX_EXACT_NANO_USD: f64 = (1_u64 << 60) as f64;

/// Money as integer nano-USD, so sums never accumulate floating-point drift.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct NanoUsd(pub i128);

impl NanoUsd {
    /// Rounds one charge to the nearest nano-USD. None when not finite or out of range.
    pub fn from_usd(usd: f64) -> Option<Self> {
        let nano = (usd * NANO_USD_PER_USD).round();
        (nano.abs() <= MAX_EXACT_NANO_USD).then_some(Self(nano as i128))
    }

    pub fn checked_add(self, other: Self) -> Option<Self> {
        self.0.checked_add(other.0).map(Self)
    }

    pub fn to_usd(self) -> f64 {
        self.0 as f64 / NANO_USD_PER_USD
    }
}

/// Cache reads as a percentage of all input: uncached, cache reads and cache writes.
/// None when there was no input.
pub fn cache_hit_pct(cached_input: u64, total_input: u64) -> Option<f64> {
    (total_input > 0).then(|| cached_input.min(total_input) as f64 / total_input as f64 * 100.0)
}

/// Price a slice of individual requests at each call's own prompt-size tier before
/// aggregating cost, category breakdown, speed premium, and cache savings.
/// Returns `None` if `calls` is empty or any call cannot be unambiguously priced.
pub fn price_calls(
    table: &RateTable,
    calls: &[Usage<'_>],
    overrides: Option<&Overrides>,
) -> Option<PricedUsage> {
    if calls.is_empty() {
        return None;
    }
    let mut cost_usd = 0.0;
    let mut speed_premium_usd = 0.0;
    let mut cache_savings_usd = 0.0;
    let mut categories = CategoryCost {
        input: 0.0,
        cache_read: 0.0,
        cache_write: 0.0,
        output: 0.0,
    };
    let mut all_split = true;
    let mut any_reported = false;
    for call in calls {
        let priced = price_usage(table, call, overrides)?;
        cost_usd += priced.cost_usd;
        speed_premium_usd += priced.speed_premium_usd;
        cache_savings_usd += priced.cache_savings_usd;
        any_reported |= priced.source == CostSource::ProviderReported;
        if let Some(cat) = priced.categories {
            categories.input += cat.input;
            categories.cache_read += cat.cache_read;
            categories.cache_write += cat.cache_write;
            categories.output += cat.output;
        } else {
            all_split = false;
        }
    }
    Some(PricedUsage {
        cost_usd,
        source: if any_reported {
            CostSource::ProviderReported
        } else {
            CostSource::ModelPriced
        },
        categories: all_split.then_some(categories),
        speed_premium_usd,
        cache_savings_usd,
    })
}

/// What the cache writes in `usage` cost above plain input. None without a quoted
/// write rate or when prompt-tier selection is ambiguous, so an unknown premium is
/// never reported as free.
pub fn cache_write_premium_usd(table: &RateTable, usage: &Usage<'_>) -> Option<f64> {
    if usage.cache_write == 0 {
        return Some(0.0);
    }
    let rate = table.model_rate(usage, None)?;
    let rates = rate.effective_rates(rate.resolve_tier(usage)?, usage.speed);
    let hour = usage.cache_write_1h.min(usage.cache_write);
    let short = usage.cache_write - hour;
    if (short > 0 && !rates.quoted_cache.write) || (hour > 0 && !rates.quoted_cache.hour) {
        return None;
    }
    Some(short as f64 * (rates.write - rates.input) + hour as f64 * (rates.hour - rates.input))
}

#[cfg(test)]
mod tests;
