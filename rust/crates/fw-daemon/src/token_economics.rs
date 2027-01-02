//! Project local token summaries using external charges or offline model rates.
#![forbid(unsafe_code)]

mod cost_ledger;
mod heartbeat_gate;
mod ledger_scan_cache;
mod rates;
pub(crate) mod state_store;

use crate::storage;
use chrono::{DateTime, Duration, NaiveDate, Utc};
use fw_core::{
    json::{Limits, parse_strict},
    secrets,
    usage_pricing::{
        NanoUsd, RateTable, Speed, Usage, cache_hit_pct, cache_write_premium_usd, price_calls,
        price_usage,
    },
};
use fw_http_proto::SCHEMA_VERSION;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, OnceLock, RwLock},
    thread::{self, JoinHandle},
    time::SystemTime,
};

const MAX_SUMMARY_BYTES: usize = 2 * 1024 * 1024;
const MAX_RATE_BYTES: usize = 16 * 1024 * 1024;
const MAX_SUMMARY_DEPTH: usize = 32;
const MAX_LABEL_BYTES: usize = 128;
const SUPPORTED_CONTRACT_VERSIONS: std::ops::RangeInclusive<u32> = 4..=6;
// Allow minor floating-point rounding drift when reconciling category subtotals against a bucket's charge.
const CATEGORY_COST_TOLERANCE_USD: f64 = 1e-6;

// Only deserialize fields used in the response. T3 also carries source paths,
// host fingerprints and access requests, which are never projected.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UsageSummary {
    contract_version: u32,
    #[serde(default)]
    read_at: Option<String>,
    #[serde(default)]
    since_day: Option<String>,
    #[serde(default)]
    until_day: Option<String>,
    buckets: Vec<Bucket>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Provider {
    Antigravity,
    Claude,
    Codex,
    Cursor,
    Grok,
    Muse,
    Opencode,
    Pi,
    #[serde(untagged)]
    Other(String),
}

impl Provider {
    fn label(&self) -> &str {
        match self {
            Self::Antigravity => "antigravity",
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Cursor => "cursor",
            Self::Grok => "grok",
            Self::Muse => "muse",
            Self::Opencode => "opencode",
            Self::Pi => "pi",
            Self::Other(provider) => model_label(provider),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum CostSource {
    ModelPriced,
    ProviderReported,
    Unpriced,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Bucket {
    #[serde(default)]
    day: Option<String>,
    /// RFC3339 start of the hour, when T3 sends hourly buckets.
    #[serde(default)]
    hour_start: Option<String>,
    provider: Provider,
    model: String,
    totals: Tokens,
    cost_usd: Option<f64>,
    cache_savings_usd: Option<f64>,
    category_cost_usd: Option<CategoryCost>,
    cost_source: Option<CostSource>,
    #[serde(default)]
    model_calls: Option<u64>,
    #[serde(default)]
    records: Option<u64>,
    /// "fast" or "ultrafast". Today's T3 summaries omit it, as they do the
    /// one-hour write count; both are applied when present.
    #[serde(default)]
    speed: Option<String>,
    /// Optional per-call usage splits so mixed prompt-size tiers price exactly.
    #[serde(default, skip_serializing)]
    calls: Option<Vec<CallUsage>>,
    /// Extra paid for cache writes over uncached input; `None` when unquoted or ambiguous.
    #[serde(skip)]
    write_premium_usd: Option<f64>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CallUsage {
    #[serde(default)]
    uncached_input_tokens: u64,
    #[serde(default)]
    cached_input_tokens: u64,
    #[serde(default)]
    cache_creation_tokens: u64,
    #[serde(default)]
    cache_creation_1h_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    reasoning_tokens: u64,
    #[serde(default)]
    speed: Option<String>,
}

fn parse_speed(raw: Option<&str>) -> Speed {
    match raw {
        Some("fast") => Speed::Fast,
        Some("ultrafast") => Speed::Ultrafast,
        _ => Speed::Standard,
    }
}

impl Bucket {
    fn usage(&self) -> Usage<'_> {
        Usage {
            model: &self.model,
            uncached_input: self.totals.uncached_input_tokens,
            cached_input: self.totals.cached_input_tokens,
            cache_write: self.totals.cache_write_tokens,
            cache_write_1h: self.totals.cache_write_1h_tokens,
            output: self.totals.output_tokens,
            reasoning: self.totals.reasoning_tokens,
            model_calls: self.model_calls.unwrap_or_default(),
            speed: parse_speed(self.speed.as_deref()),
            ..Usage::default()
        }
    }

    fn call_usages(&self) -> Option<Vec<Usage<'_>>> {
        let calls = self.calls.as_deref().filter(|c| !c.is_empty())?;
        if self.model_calls.is_some_and(|n| n != calls.len() as u64) {
            return None;
        }
        let mut sum = Tokens::default();
        for c in calls {
            sum.add(&Tokens {
                uncached_input_tokens: c.uncached_input_tokens,
                cached_input_tokens: c.cached_input_tokens,
                cache_write_tokens: c.cache_creation_tokens,
                cache_write_1h_tokens: c.cache_creation_1h_tokens,
                output_tokens: c.output_tokens,
                reasoning_tokens: c.reasoning_tokens,
            })?;
        }
        if sum != self.totals {
            return None;
        }
        Some(
            calls
                .iter()
                .map(|c| Usage {
                    model: &self.model,
                    uncached_input: c.uncached_input_tokens,
                    cached_input: c.cached_input_tokens,
                    cache_write: c.cache_creation_tokens,
                    cache_write_1h: c.cache_creation_1h_tokens,
                    output: c.output_tokens,
                    reasoning: c.reasoning_tokens,
                    model_calls: 1,
                    speed: parse_speed(c.speed.as_deref().or(self.speed.as_deref())),
                    ..Usage::default()
                })
                .collect(),
        )
    }

    fn fill_write_premium(&mut self, rates: Option<&RateTable>) {
        self.write_premium_usd = if let Some(calls) = self.call_usages() {
            if calls.iter().all(|c| c.cache_write == 0) {
                self.write_premium_usd = Some(0.0);
                return;
            }
            rates.and_then(|rates| {
                let mut total = 0.0;
                for call in &calls {
                    total += cache_write_premium_usd(rates, call)?;
                }
                Some(total)
            })
        } else if self.calls.is_some() {
            None
        } else if self.totals.cache_write_tokens == 0 {
            Some(0.0)
        } else {
            rates.and_then(|rates| cache_write_premium_usd(rates, &self.usage()))
        };
    }

    fn fill_missing_cost(&mut self, rates: &RateTable) {
        if self.cost_usd.is_some() && !matches!(self.cost_source, Some(CostSource::Unpriced)) {
            return;
        }
        let priced = if let Some(calls) = self.call_usages() {
            price_calls(rates, &calls, None)
        } else if self.calls.is_some() {
            None
        } else {
            price_usage(rates, &self.usage(), None)
        };
        let Some(priced) = priced else {
            return;
        };
        let category = priced.categories.map(|cost| CategoryCost {
            input: cost.input,
            cache_read: cost.cache_read,
            cache_write: cost.cache_write,
            output: cost.output,
        });
        if add_usd(0.0, priced.cost_usd).is_some()
            && category
                .as_ref()
                .is_none_or(|cost| cost.subtotal().is_some())
        {
            self.cost_usd = Some(priced.cost_usd);
            self.cache_savings_usd = add_usd(0.0, priced.cache_savings_usd);
            self.category_cost_usd = category;
            self.cost_source = Some(CostSource::ModelPriced);
        }
    }
}

#[derive(Default, Deserialize, Serialize, PartialEq)]
struct Tokens {
    #[serde(rename(deserialize = "uncachedInputTokens"))]
    uncached_input_tokens: u64,
    #[serde(rename(deserialize = "cachedInputTokens"))]
    cached_input_tokens: u64,
    #[serde(rename(deserialize = "cacheCreationTokens"))]
    cache_write_tokens: u64,
    #[serde(rename(deserialize = "outputTokens"))]
    output_tokens: u64,
    #[serde(rename(deserialize = "reasoningTokens"))]
    reasoning_tokens: u64,
    /// Subset of `cache_write_tokens`, used only for pricing.
    #[serde(
        default,
        rename(deserialize = "cacheCreation1hTokens"),
        skip_serializing
    )]
    cache_write_1h_tokens: u64,
}

impl Tokens {
    fn add(&mut self, other: &Self) -> Option<()> {
        self.uncached_input_tokens = self
            .uncached_input_tokens
            .checked_add(other.uncached_input_tokens)?;
        self.cached_input_tokens = self
            .cached_input_tokens
            .checked_add(other.cached_input_tokens)?;
        self.cache_write_tokens = self
            .cache_write_tokens
            .checked_add(other.cache_write_tokens)?;
        self.cache_write_1h_tokens = self
            .cache_write_1h_tokens
            .checked_add(other.cache_write_1h_tokens)?;
        self.output_tokens = self.output_tokens.checked_add(other.output_tokens)?;
        self.reasoning_tokens = self.reasoning_tokens.checked_add(other.reasoning_tokens)?;
        Some(())
    }

    fn input(&self) -> Option<u64> {
        self.uncached_input_tokens
            .checked_add(self.cached_input_tokens)?
            .checked_add(self.cache_write_tokens)
    }

    fn processed(&self) -> Option<u64> {
        // T3 counts reasoning inside output, and cache writes inside input.
        self.input()?.checked_add(self.output_tokens)
    }
}

#[derive(Default, Deserialize, Serialize)]
struct CategoryCost {
    input: f64,
    #[serde(rename(deserialize = "cacheRead"))]
    cache_read: f64,
    #[serde(rename(deserialize = "cacheWrite"))]
    cache_write: f64,
    output: f64,
}

impl CategoryCost {
    fn subtotal(&self) -> Option<f64> {
        let sum = add_usd(0.0, self.input)?;
        let sum = add_usd(sum, self.cache_read)?;
        let sum = add_usd(sum, self.cache_write)?;
        add_usd(sum, self.output)
    }

    fn values(&self) -> [f64; 4] {
        [self.input, self.cache_read, self.cache_write, self.output]
    }
}

fn add_usd(total: f64, amount: f64) -> Option<f64> {
    let sum = total + amount;
    (amount >= 0.0 && sum.is_finite()).then_some(sum)
}

/// Exact accumulation of a non-negative charge.
fn add_nano(total: NanoUsd, amount: f64) -> Option<NanoUsd> {
    (amount >= 0.0)
        .then(|| NanoUsd::from_usd(amount))
        .flatten()
        .and_then(|amount| total.checked_add(amount))
}

#[derive(Default)]
struct Aggregate {
    tokens: Tokens,
    has_priced_bucket: bool,
    has_unpriced_bucket: bool,
    has_known_savings: bool,
    has_unknown_savings: bool,
    unpriced_tokens: u64,
    cost_usd: NanoUsd,
    cache_savings_usd: NanoUsd,
    category_cost: [NanoUsd; 4],
    write_premium: NanoUsd,
    has_unknown_premium: bool,
    records: u64,
    has_unknown_records: bool,
}

#[derive(Serialize)]
struct Economics {
    #[serde(flatten)]
    tokens: Tokens,
    processed_tokens: u64,
    cache_hit_pct: Option<f64>,
    cost_complete: bool,
    unpriced_tokens: u64,
    unpriced_pct: Option<f64>,
    total_cost_usd: Option<f64>,
    cache_savings_usd: Option<f64>,
    priced_cost_usd: Option<f64>,
    priced_cache_savings_usd: Option<f64>,
    net_cache_savings_usd: Option<f64>,
    unpriced_share: Option<f64>,
    savings_multiplier: Option<f64>,
    records: Option<u64>,
}

#[derive(Serialize)]
struct Payload {
    schema_version: u8,
    available: bool,
    window: Value,
    #[serde(flatten)]
    totals: Economics,
    cost_by_type: Option<Value>,
    priced_cost_by_type: Option<Value>,
    by_provider: Vec<Value>,
    by_model: Vec<Value>,
    daily: Vec<Value>,
    by_range: BTreeMap<&'static str, Value>,
    buckets_by_range: BTreeMap<&'static str, Vec<Value>>,
}

impl Aggregate {
    fn add(&mut self, bucket: &Bucket) -> Option<()> {
        self.tokens.add(&bucket.totals)?;
        match bucket.records {
            Some(records) => self.records = self.records.checked_add(records)?,
            None => self.has_unknown_records = true,
        }
        match bucket.write_premium_usd {
            Some(premium) => {
                self.write_premium = self
                    .write_premium
                    .checked_add(NanoUsd::from_usd(premium)?)?;
            }
            None => self.has_unknown_premium = true,
        }
        let cost_usd = bucket
            .cost_usd
            .filter(|_| !matches!(bucket.cost_source, Some(CostSource::Unpriced)));
        let Some(cost_usd) = cost_usd else {
            self.has_unpriced_bucket = true;
            self.unpriced_tokens = self
                .unpriced_tokens
                .checked_add(bucket.totals.processed()?)?;
            return Some(());
        };
        self.has_priced_bucket = true;
        self.cost_usd = add_nano(self.cost_usd, cost_usd)?;
        if let Some(savings) = bucket.cache_savings_usd {
            self.has_known_savings = true;
            self.cache_savings_usd = add_nano(self.cache_savings_usd, savings)?;
        } else {
            self.has_unknown_savings = true;
        }
        if let Some(category) = &bucket.category_cost_usd {
            let subtotal = category.subtotal()?;
            if subtotal <= cost_usd + CATEGORY_COST_TOLERANCE_USD {
                for (total, amount) in self.category_cost.iter_mut().zip(category.values()) {
                    *total = add_nano(*total, amount)?;
                }
            }
        }
        Some(())
    }

    fn cost_by_type_json(&self) -> Value {
        let [input, cache_read, cache_write, output] = self.category_cost;
        let unsplit = self.cost_usd.0 - input.0 - cache_read.0 - cache_write.0 - output.0;
        json!({
            "input": input.to_usd(),
            "cache_read": cache_read.to_usd(),
            "cache_write": cache_write.to_usd(),
            "output": output.to_usd(),
            "unsplit": NanoUsd(unsplit.max(0)).to_usd(),
        })
    }

    fn finish(self) -> Option<Economics> {
        let input = self.tokens.input()?;
        let processed = self.tokens.processed()?;
        let cost_complete = !self.has_unpriced_bucket;
        let total_cost = cost_complete.then_some(self.cost_usd);
        let savings =
            (cost_complete && !self.has_unknown_savings).then_some(self.cache_savings_usd);
        let net_savings = savings
            .filter(|_| !self.has_unknown_premium)
            .map(|savings| NanoUsd(savings.0 - self.write_premium.0).to_usd());
        Some(Economics {
            processed_tokens: processed,
            cache_hit_pct: cache_hit_pct(self.tokens.cached_input_tokens, input),
            net_cache_savings_usd: net_savings,
            unpriced_share: (processed > 0)
                .then_some(self.unpriced_tokens as f64 / processed as f64),
            savings_multiplier: savings
                .zip(total_cost.filter(|cost| cost.0 > 0))
                .map(|(savings, cost)| savings.to_usd() / cost.to_usd()),
            records: (!self.has_unknown_records).then_some(self.records),
            tokens: self.tokens,
            cost_complete,
            unpriced_tokens: self.unpriced_tokens,
            unpriced_pct: (processed > 0)
                .then_some(self.unpriced_tokens as f64 / processed as f64 * 100.0),
            total_cost_usd: total_cost.map(NanoUsd::to_usd),
            cache_savings_usd: savings.map(NanoUsd::to_usd),
            priced_cost_usd: self.has_priced_bucket.then(|| self.cost_usd.to_usd()),
            priced_cache_savings_usd: self
                .has_known_savings
                .then(|| self.cache_savings_usd.to_usd()),
        })
    }
}

fn model_label(model: &str) -> &str {
    // Allow ordinary model IDs and a single provider namespace. Drop path-like
    // strings, URL-like strings and credential material even in the model field.
    let mut segments = model.split('/');
    let identifier = |s: &str| {
        s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-_:".contains(&b))
    };
    let windows_drive =
        matches!(model.as_bytes(), [drive, b':', ..] if drive.is_ascii_alphabetic());
    if model.len() <= MAX_LABEL_BYTES
        && !windows_drive
        && segments.next().is_some_and(identifier)
        && segments.next().is_none_or(identifier)
        && segments.next().is_none()
        && !secrets::looks_like_raw_secret(model, false)
    {
        model
    } else {
        secrets::REDACTED
    }
}

fn valid_day(day: &str) -> Option<NaiveDate> {
    (day.len() == 10)
        .then(|| NaiveDate::parse_from_str(day, "%Y-%m-%d").ok())
        .flatten()
}

fn valid_timestamp(ts: &str) -> Option<&str> {
    DateTime::parse_from_rfc3339(ts).ok().map(|_| ts)
}

fn unwrap_summary_value(value: Value) -> Option<Value> {
    if value.get("buckets").is_some() {
        return Some(value);
    }
    let entries = value.get("entries")?.as_array()?;
    let mut best: Option<(Option<DateTime<Utc>>, &Value)> = None;
    for entry in entries {
        let Some(summary) = entry.get("summary").filter(|v| v.is_object()) else {
            continue;
        };
        let stamp = summary
            .get("readAt")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<DateTime<Utc>>().ok());
        let replace = match &best {
            None => true,
            Some((prev, _)) => match (prev, stamp) {
                (Some(p), Some(cur)) => cur >= *p,
                (None, Some(_)) => true,
                (None, None) => true,
                (Some(_), None) => false,
            },
        };
        if replace {
            best = Some((stamp, summary));
        }
    }
    best.map(|(_, s)| s.clone())
}

struct Rollup {
    totals: Economics,
    cost_by_type: Option<Value>,
    priced_cost_by_type: Option<Value>,
    by_provider: Vec<Value>,
    by_model: Vec<Value>,
    daily: Vec<Value>,
}

#[cfg(test)]
pub(crate) mod tests;

include!("token_economics/rollups.rs");

include!("token_economics/worker.rs");
