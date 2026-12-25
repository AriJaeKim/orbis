//! Project local token summaries using external charges or offline model rates.
#![forbid(unsafe_code)]

mod cost_ledger;

use crate::{http::SCHEMA_VERSION, storage};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use fw_core::{
    json::{Limits, parse_strict},
    secrets,
    usage_pricing::{
        NanoUsd, RateTable, Speed, Usage, cache_hit_pct, cache_write_premium_usd, price_usage,
    },
};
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
    model_calls: u64,
    #[serde(default)]
    records: Option<u64>,
    /// "fast" or "ultrafast". Today's T3 summaries omit it, as they do the
    /// one-hour write count; both are applied when present.
    #[serde(default)]
    speed: Option<String>,
    /// Extra paid for cache writes over uncached input; `None` when unquoted.
    #[serde(skip)]
    write_premium_usd: Option<f64>,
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
            model_calls: self.model_calls,
            speed: match self.speed.as_deref() {
                Some("fast") => Speed::Fast,
                Some("ultrafast") => Speed::Ultrafast,
                _ => Speed::Standard,
            },
            ..Usage::default()
        }
    }

    fn fill_write_premium(&mut self, rates: Option<&RateTable>) {
        self.write_premium_usd = if self.totals.cache_write_tokens == 0 {
            Some(0.0)
        } else {
            rates.and_then(|rates| cache_write_premium_usd(rates, &self.usage()))
        };
    }

    fn fill_missing_cost(&mut self, rates: &RateTable) {
        if self.cost_usd.is_some() && !matches!(self.cost_source, Some(CostSource::Unpriced)) {
            return;
        }
        let Some(priced) = price_usage(rates, &self.usage(), None) else {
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

#[derive(Default, Deserialize, Serialize)]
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

fn build_rollup(buckets: &[&Bucket]) -> Option<Rollup> {
    let mut total = Aggregate::default();
    let mut providers = BTreeMap::<&str, Aggregate>::new();
    let mut models = BTreeMap::<(&str, &str), Aggregate>::new();
    let mut days = BTreeMap::<String, Aggregate>::new();
    for bucket in buckets {
        total.add(bucket)?;
        let provider = bucket.provider.label();
        providers.entry(provider).or_default().add(bucket)?;
        models
            .entry((provider, model_label(&bucket.model)))
            .or_default()
            .add(bucket)?;
        if let Some(day) = bucket.day.as_deref().filter(|d| valid_day(d).is_some()) {
            days.entry(day.to_owned()).or_default().add(bucket)?;
        }
    }
    let cost_by_type = (!total.has_unpriced_bucket).then(|| total.cost_by_type_json());
    let priced_cost_by_type = total.has_priced_bucket.then(|| total.cost_by_type_json());
    let by_provider = providers
        .into_iter()
        .map(|(provider, aggregate)| {
            Some(json!({ "provider": provider, "totals": aggregate.finish()? }))
        })
        .collect::<Option<Vec<_>>>()?;
    let by_model = models
        .into_iter()
        .map(|((provider, model), aggregate)| {
            Some(json!({ "provider": provider, "model": model, "totals": aggregate.finish()? }))
        })
        .collect::<Option<Vec<_>>>()?;
    let daily = days
        .into_iter()
        .map(|(day, aggregate)| {
            let totals = aggregate.finish()?;
            Some(json!({
                "day": day,
                "processed_tokens": totals.processed_tokens,
                "cached_input_tokens": totals.tokens.cached_input_tokens,
                "uncached_input_tokens": totals.tokens.uncached_input_tokens,
                "cache_write_tokens": totals.tokens.cache_write_tokens,
                "output_tokens": totals.tokens.output_tokens,
                "reasoning_tokens": totals.tokens.reasoning_tokens,
                "cache_hit_pct": totals.cache_hit_pct,
                "cost_complete": totals.cost_complete,
                "unpriced_tokens": totals.unpriced_tokens,
                "unpriced_pct": totals.unpriced_pct,
                "total_cost_usd": totals.total_cost_usd,
                "cache_savings_usd": totals.cache_savings_usd,
                "priced_cost_usd": totals.priced_cost_usd,
                "priced_cache_savings_usd": totals.priced_cache_savings_usd,
                "net_cache_savings_usd": totals.net_cache_savings_usd,
                "records": totals.records,
            }))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(Rollup {
        totals: total.finish()?,
        cost_by_type,
        priced_cost_by_type,
        by_provider,
        by_model,
        daily,
    })
}

fn rollup_value(r: &Rollup) -> Option<Value> {
    Some(json!({
        "totals": serde_json::to_value(&r.totals).ok()?,
        "cost_by_type": r.cost_by_type,
        "priced_cost_by_type": r.priced_cost_by_type,
        "by_provider": r.by_provider,
        "by_model": r.by_model,
        "daily": r.daily,
    }))
}

/// Token histogram rows for one range, one per start time and provider.
/// `uncached_input_tokens` includes cache writes so rows add up to processed.
fn histogram(buckets: &[&Bucket], hourly: bool) -> Option<Vec<Value>> {
    let mut rows = BTreeMap::<(&str, &str), [u64; 3]>::new();
    for bucket in buckets {
        let day = bucket.day.as_deref().filter(|d| valid_day(d).is_some());
        let hour = bucket
            .hour_start
            .as_deref()
            .filter(|_| hourly)
            .and_then(valid_timestamp);
        let Some(start_at) = hour.or(day) else {
            continue;
        };
        let row = rows.entry((start_at, bucket.provider.label())).or_default();
        let totals = &bucket.totals;
        let uncached = totals
            .uncached_input_tokens
            .checked_add(totals.cache_write_tokens)?;
        let amounts = [totals.cached_input_tokens, uncached, totals.output_tokens];
        for (total, amount) in row.iter_mut().zip(amounts) {
            *total = total.checked_add(amount)?;
        }
    }
    Some(
        rows.into_iter()
            .map(|((start_at, provider), [cached, uncached, output])| {
                json!({
                    "start_at": start_at,
                    "provider": provider,
                    "cached_input_tokens": cached,
                    "uncached_input_tokens": uncached,
                    "output_tokens": output,
                })
            })
            .collect(),
    )
}

fn hour_of(bucket: &Bucket) -> Option<DateTime<Utc>> {
    bucket.hour_start.as_deref()?.parse().ok()
}

fn project(bytes: &[u8], rates: Option<&RateTable>) -> Option<Value> {
    let raw = parse_strict(
        bytes,
        Limits {
            max_bytes: MAX_SUMMARY_BYTES,
            max_depth: MAX_SUMMARY_DEPTH,
        },
    )
    .ok()?;
    let value = unwrap_summary_value(raw)?;
    // serde structs can also decode positional arrays. T3 carries named objects.
    for bucket in value.get("buckets")?.as_array()? {
        if !bucket.get("totals").is_some_and(Value::is_object)
            || bucket
                .get("categoryCostUsd")
                .is_some_and(|v| !v.is_null() && !v.is_object())
        {
            return None;
        }
    }
    let mut summary: UsageSummary = serde_json::from_value(value).ok()?;
    if !SUPPORTED_CONTRACT_VERSIONS.contains(&summary.contract_version)
        || summary.buckets.is_empty()
    {
        return None;
    }

    for bucket in &mut summary.buckets {
        bucket.fill_write_premium(rates);
        if let Some(rates) = rates {
            bucket.fill_missing_cost(rates);
        }
    }

    let all_refs: Vec<&Bucket> = summary.buckets.iter().collect();
    let all_rollup = build_rollup(&all_refs)?;
    let mut by_range = BTreeMap::new();
    by_range.insert("all", rollup_value(&all_rollup)?);
    let mut buckets_by_range = BTreeMap::new();
    buckets_by_range.insert("all", histogram(&all_refs, false)?);

    let anchor = summary
        .buckets
        .iter()
        .filter_map(|b| b.day.as_deref().and_then(valid_day))
        .max();
    if let Some(anchor_day) = anchor {
        for (label, span_days) in [("3d", 2i64), ("7d", 6i64), ("30d", 29i64)] {
            let cutoff = anchor_day - Duration::days(span_days);
            let slice: Vec<&Bucket> = summary
                .buckets
                .iter()
                .filter(|b| {
                    b.day
                        .as_deref()
                        .and_then(valid_day)
                        .is_some_and(|d| d >= cutoff)
                })
                .collect();
            if !slice.is_empty() {
                let r = build_rollup(&slice)?;
                by_range.insert(label, rollup_value(&r)?);
                buckets_by_range.insert(label, histogram(&slice, label == "3d")?);
            }
        }
    }

    // A rolling day needs hourly buckets; daily ones cannot say which hours.
    if summary.buckets.iter().all(|b| hour_of(b).is_some())
        && let Some(latest) = summary.buckets.iter().filter_map(hour_of).max()
    {
        let cutoff = latest - Duration::hours(23);
        let slice: Vec<&Bucket> = summary
            .buckets
            .iter()
            .filter(|b| hour_of(b).is_some_and(|at| at >= cutoff))
            .collect();
        let r = build_rollup(&slice)?;
        by_range.insert("24h", rollup_value(&r)?);
        buckets_by_range.insert("24h", histogram(&slice, true)?);
    }

    let window = json!({
        "since_day": summary.since_day.as_deref().filter(|d| valid_day(d).is_some()),
        "until_day": summary.until_day.as_deref().filter(|d| valid_day(d).is_some()),
        "read_at": summary.read_at.as_deref().and_then(valid_timestamp),
    });

    serde_json::to_value(Payload {
        schema_version: SCHEMA_VERSION,
        available: true,
        window,
        totals: all_rollup.totals,
        cost_by_type: all_rollup.cost_by_type,
        priced_cost_by_type: all_rollup.priced_cost_by_type,
        by_provider: all_rollup.by_provider,
        by_model: all_rollup.by_model,
        daily: all_rollup.daily,
        by_range,
        buckets_by_range,
    })
    .ok()
}

pub(crate) type SummaryReader = Box<dyn Fn(&Path) -> io::Result<Vec<u8>> + Send + Sync>;

pub(crate) fn unavailable_value() -> Value {
    json!({ "schema_version": SCHEMA_VERSION, "available": false, "cache_hit_pct": null })
}

#[cfg(test)]
pub(crate) fn read_summary(path: Option<&Path>) -> Value {
    path.and_then(|path| storage::read(path, MAX_SUMMARY_BYTES).ok())
        .and_then(|bytes| project(&bytes, None))
        .unwrap_or_else(unavailable_value)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FileGeneration {
    Missing,
    Invalid,
    Present {
        len: u64,
        modified: Option<SystemTime>,
        #[cfg(unix)]
        dev: u64,
        #[cfg(unix)]
        ino: u64,
        #[cfg(unix)]
        ctime: i64,
        #[cfg(unix)]
        ctime_nsec: i64,
        #[cfg(windows)]
        attributes: u32,
        #[cfg(windows)]
        last_write_time: u64,
        #[cfg(windows)]
        creation_time: u64,
    },
}

fn probe_generation(path: &Path) -> FileGeneration {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return FileGeneration::Missing,
        Err(_) => return FileGeneration::Invalid,
    };
    if storage::is_reparse_or_symlink(&meta) || !meta.is_file() {
        return FileGeneration::Invalid;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        FileGeneration::Present {
            len: meta.len(),
            modified: meta.modified().ok(),
            dev: meta.dev(),
            ino: meta.ino(),
            ctime: meta.ctime(),
            ctime_nsec: meta.ctime_nsec(),
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        FileGeneration::Present {
            len: meta.len(),
            modified: meta.modified().ok(),
            attributes: meta.file_attributes(),
            last_write_time: meta.last_write_time(),
            creation_time: meta.creation_time(),
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        FileGeneration::Present {
            len: meta.len(),
            modified: meta.modified().ok(),
        }
    }
}

struct WorkerState {
    refresh_requested: bool,
    in_flight: bool,
    shutdown: bool,
}

struct WorkerSync {
    state: Mutex<WorkerState>,
    cvar: Condvar,
}

/// Coalescing background cache for `/v1/token-economics`.
///
/// Only the sanitized, projected `Arc<Value>` is published to HTTP readers;
/// raw summary bytes and deserialized structs never leave the background worker.
pub(crate) struct TokenEconomicsCache {
    published: Arc<RwLock<Arc<Value>>>,
    sync: Option<Arc<WorkerSync>>,
    worker: Option<JoinHandle<()>>,
    pr_dir: Arc<OnceLock<PathBuf>>,
}

impl TokenEconomicsCache {
    pub(crate) fn spawn(path: Option<PathBuf>, rate_path: Option<PathBuf>) -> Self {
        Self::spawn_with_reader(
            path,
            rate_path,
            Box::new(|p| storage::read(p, MAX_SUMMARY_BYTES)),
        )
    }

    pub(crate) fn spawn_with_reader(
        path: Option<PathBuf>,
        rate_path: Option<PathBuf>,
        reader: SummaryReader,
    ) -> Self {
        let published = Arc::new(RwLock::new(Arc::new(unavailable_value())));
        let pr_dir = Arc::new(OnceLock::new());
        let Some(path) = path else {
            return Self {
                published,
                sync: None,
                worker: None,
                pr_dir,
            };
        };

        let sync = Arc::new(WorkerSync {
            state: Mutex::new(WorkerState {
                refresh_requested: true,
                in_flight: false,
                shutdown: false,
            }),
            cvar: Condvar::new(),
        });
        let worker_published = Arc::clone(&published);
        let worker_sync = Arc::clone(&sync);
        let worker_pr_dir = Arc::clone(&pr_dir);
        let handle = thread::Builder::new()
            .name("fw-token-econ".into())
            .spawn(move || {
                run_worker(
                    path,
                    rate_path,
                    reader,
                    worker_published,
                    worker_sync,
                    worker_pr_dir,
                );
            })
            .ok();

        if handle.is_none() {
            return Self {
                published,
                sync: None,
                worker: None,
                pr_dir,
            };
        }

        Self {
            published,
            sync: Some(sync),
            worker: handle,
            pr_dir,
        }
    }

    /// Attach cost-per-merged-PR and Colab CU attribution from the daemon state
    /// directory. The first directory wins.
    pub(crate) fn set_pr_dir(&self, dir: &Path) {
        if self.pr_dir.set(dir.to_path_buf()).is_ok() {
            self.trigger_refresh();
        }
    }

    pub(crate) fn snapshot(&self) -> Arc<Value> {
        Arc::clone(
            &self
                .published
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    pub(crate) fn trigger_refresh(&self) {
        let Some(sync) = &self.sync else {
            return;
        };
        let mut state = sync
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !state.shutdown && !state.refresh_requested {
            state.refresh_requested = true;
            sync.cvar.notify_all();
        }
    }

    #[cfg(test)]
    pub(crate) fn wait_for_idle(&self) {
        let Some(sync) = &self.sync else {
            return;
        };
        let mut state = sync
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while !state.shutdown && (state.refresh_requested || state.in_flight) {
            state = sync
                .cvar
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

impl Drop for TokenEconomicsCache {
    fn drop(&mut self) {
        if let Some(sync) = &self.sync {
            let mut state = sync
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.shutdown = true;
            sync.cvar.notify_all();
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

/// Side inputs outside the T3 summary, and their generations.
#[derive(PartialEq)]
struct Attribution {
    dir: PathBuf,
    budgets: Vec<PathBuf>,
    generations: Vec<FileGeneration>,
}

impl Attribution {
    fn probe(dir: &Path) -> Self {
        let budgets = crate::colab_pacing::default_budget_paths();
        let generations = ["open_prs_cache.json", "merged_prs_cache.json"]
            .iter()
            .map(|name| probe_generation(&dir.join(name)))
            .chain(budgets.iter().map(|path| probe_generation(path)))
            .collect();
        Self {
            dir: dir.to_path_buf(),
            budgets,
            generations,
        }
    }

    fn attach(&self, value: &mut Value) {
        if value["available"] != true {
            return;
        }
        let daily = value["daily"].as_array().map_or(&[][..], Vec::as_slice);
        value["cost_per_merged_pr"] = cost_ledger::rollup(&self.dir, daily);
        value["colab"] = crate::colab_pacing::cu_attribution(&self.budgets, Utc::now());
    }
}

fn run_worker(
    path: PathBuf,
    rate_path: Option<PathBuf>,
    reader: SummaryReader,
    published: Arc<RwLock<Arc<Value>>>,
    sync: Arc<WorkerSync>,
    pr_dir: Arc<OnceLock<PathBuf>>,
) {
    let mut last_attribution = None;
    let mut projected = unavailable_value();
    let mut last_generation = None;
    let mut last_rate_generation = None;
    let mut rates = None;
    loop {
        {
            let mut state = sync
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            while !state.shutdown && !state.refresh_requested {
                state = sync
                    .cvar
                    .wait(state)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            if state.shutdown {
                break;
            }
            state.refresh_requested = false;
            state.in_flight = true;
        }

        let rate_generation = rate_path.as_deref().map(probe_generation);
        let rates_changed = rate_generation != last_rate_generation;
        if rates_changed {
            rates = rate_path
                .as_deref()
                .filter(|_| matches!(rate_generation, Some(FileGeneration::Present { .. })))
                .and_then(|path| storage::read(path, MAX_RATE_BYTES).ok())
                .and_then(|bytes| {
                    parse_strict(
                        &bytes,
                        Limits {
                            max_bytes: MAX_RATE_BYTES,
                            max_depth: MAX_SUMMARY_DEPTH,
                        },
                    )
                    .ok()
                })
                .map(|document| {
                    let table_doc = document
                        .get("document")
                        .filter(|v| v.is_object())
                        .unwrap_or(&document);
                    RateTable::parse(table_doc)
                });
            last_rate_generation = rate_generation;
        }

        let generation = probe_generation(&path);
        let summary_changed = rates_changed || last_generation.as_ref() != Some(&generation);
        if summary_changed {
            projected = match &generation {
                FileGeneration::Present { .. } => reader(&path)
                    .ok()
                    .and_then(|bytes| project(&bytes, rates.as_ref()))
                    .unwrap_or_else(unavailable_value),
                FileGeneration::Missing | FileGeneration::Invalid => unavailable_value(),
            };
            last_generation = Some(generation);
        }

        let attribution = pr_dir.get().map(|dir| Attribution::probe(dir));
        if summary_changed || attribution != last_attribution {
            let mut value = projected.clone();
            if let Some(attribution) = &attribution {
                attribution.attach(&mut value);
            }
            *published
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::new(value);
            last_attribution = attribution;
        }

        let mut state = sync
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.in_flight = false;
        sync.cvar.notify_all();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn summary_fixture() -> Value {
        json!({
            "contractVersion": 6,
            "buckets": [{
                "provider": "codex",
                "model": "example/model-1.2",
                "totals": {
                    "uncachedInputTokens": 20, "cachedInputTokens": 60,
                    "cacheCreationTokens": 20, "outputTokens": 40, "reasoningTokens": 10,
                },
                "costUsd": 8.0,
                "cacheSavingsUsd": 3.0,
                "categoryCostUsd": { "input": 1.0, "cacheRead": 1.0, "cacheWrite": 2.0, "output": 4.0 },
                "costSource": "modelPriced",
                "sourcePath": "discard-source-path"
            }],
            "sources": [{ "fingerprint": { "hostId": "discard-host-id" } }],
        })
    }

    fn project_fixture(value: &Value) -> Option<Value> {
        project(&serde_json::to_vec(value).unwrap(), None)
    }

    #[test]
    fn projects_token_and_cost_totals_without_source_metadata() {
        let mut summary = summary_fixture();
        let mut second = summary["buckets"][0].clone();
        second["provider"] = json!("claude");
        second["costUsd"] = json!(2.0);
        second["cacheSavingsUsd"] = json!(0.5);
        second["costSource"] = json!("providerReported");
        second.as_object_mut().unwrap().remove("categoryCostUsd");
        summary["buckets"].as_array_mut().unwrap().push(second);
        let projected = project_fixture(&summary).unwrap();
        for (key, expected) in [
            ("processed_tokens", 280),
            ("cached_input_tokens", 120),
            ("uncached_input_tokens", 40),
            ("cache_write_tokens", 40),
            ("output_tokens", 80),
            ("reasoning_tokens", 20),
        ] {
            assert_eq!(projected[key], expected);
        }
        assert_eq!(projected["cache_hit_pct"], 60.0);
        assert_eq!(projected["cost_complete"], true);
        assert_eq!(projected["unpriced_tokens"], 0);
        assert_eq!(projected["total_cost_usd"], 10.0);
        assert_eq!(projected["cache_savings_usd"], 3.5);
        assert_eq!(
            projected["cost_by_type"],
            json!({
                "input": 1.0, "cache_read": 1.0, "cache_write": 2.0, "output": 4.0, "unsplit": 2.0
            })
        );
        assert_eq!(projected["by_provider"][0]["provider"], "claude");
        assert_eq!(
            projected["by_provider"][0]["totals"]["processed_tokens"],
            140
        );
        assert_eq!(projected["by_model"].as_array().unwrap().len(), 2);
        assert_eq!(projected["by_model"][1]["model"], "example/model-1.2");
        assert_eq!(projected["by_model"][1]["totals"]["total_cost_usd"], 8.0);
        assert!(!projected.to_string().contains("discard-"));
    }

    #[test]
    fn mixed_pricing_hides_partial_costs_at_each_affected_level() {
        let mut summary = summary_fixture();
        let mut unpriced = summary["buckets"][0].clone();
        unpriced["costSource"] = json!("unpriced");
        let mut priced = summary["buckets"][0].clone();
        priced["provider"] = json!("claude");
        summary["buckets"]
            .as_array_mut()
            .unwrap()
            .extend([unpriced, priced]);

        let projected = project_fixture(&summary).unwrap();
        for totals in [
            &projected,
            &projected["by_provider"][1]["totals"],
            &projected["by_model"][1]["totals"],
        ] {
            assert_eq!(totals["cost_complete"], false);
            assert_eq!(totals["unpriced_tokens"], 140);
            assert_eq!(totals.get("total_cost_usd"), Some(&Value::Null));
            assert_eq!(totals.get("cache_savings_usd"), Some(&Value::Null));
        }
        assert_eq!(projected.get("cost_by_type"), Some(&Value::Null));
        let priced = &projected["by_provider"][0]["totals"];
        assert_eq!(priced["cost_complete"], true);
        assert_eq!(priced["unpriced_tokens"], 0);
        assert_eq!(priced["total_cost_usd"], 8.0);
    }

    #[test]
    fn future_provider_names_are_supported_and_sanitized() {
        let mut summary = summary_fixture();
        for (provider, label) in [
            ("future-provider", "future-provider"),
            ("C:/private", secrets::REDACTED),
        ] {
            summary["buckets"][0]["provider"] = json!(provider);
            let projected = project_fixture(&summary).unwrap();
            assert_eq!(projected["by_provider"][0]["provider"], label);
            assert_eq!(projected["by_model"][0]["provider"], label);
        }
    }

    #[test]
    fn distinguishes_unknown_from_measured_zero() {
        let mut summary = summary_fixture();
        let bucket = &mut summary["buckets"][0];
        bucket["totals"]["cachedInputTokens"] = json!(0);
        bucket["costSource"] = json!("unpriced");
        bucket["model"] = json!("/discard/model");
        let projected = project_fixture(&summary).unwrap();
        assert_eq!(projected["cache_hit_pct"], 0.0);
        assert!(projected["total_cost_usd"].is_null());
        assert!(projected["cache_savings_usd"].is_null());
        assert!(projected["cost_by_type"].is_null());
        assert_eq!(projected["by_model"][0]["model"], secrets::REDACTED);

        let totals = &mut summary["buckets"][0]["totals"];
        totals["uncachedInputTokens"] = json!(0);
        totals["cacheCreationTokens"] = json!(0);
        let projected = project_fixture(&summary).unwrap();
        assert_eq!(projected["processed_tokens"], 40);
        assert!(projected["cache_hit_pct"].is_null());
    }

    #[test]
    fn rejects_malformed_or_unsupported_summaries() {
        for bytes in [
            br#"{"contractVersion":6,"contractVersion":6,"buckets":[]}"#.as_slice(),
            br#"{"contractVersion":6,"buckets":[]} true"#,
            br#"{"contractVersion":6,"buckets":[]}"#,
            br#"{"contractVersion":6,"buckets":null}"#,
        ] {
            assert!(project(bytes, None).is_none());
        }
        let mut summary = summary_fixture();
        summary["contractVersion"] = json!(7);
        assert!(project_fixture(&summary).is_none());
        summary["contractVersion"] = json!(6);
        for invalid in [json!(-1), json!("60"), json!(1.5), json!(u64::MAX)] {
            summary["buckets"][0]["totals"]["cachedInputTokens"] = invalid;
            assert!(project_fixture(&summary).is_none());
        }
        summary["buckets"][0]["totals"] = json!([20, 60, 20, 40, 10]);
        assert!(project_fixture(&summary).is_none());
    }

    #[test]
    fn reads_only_present_valid_files_within_the_size_limit() {
        let dir = storage::tests::temp_root("fw-token-economics");
        let path = dir.join("summary.json");
        let unavailable =
            json!({ "schema_version": SCHEMA_VERSION, "available": false, "cache_hit_pct": null });
        assert_eq!(read_summary(None), unavailable);
        assert_eq!(read_summary(Some(&path)), unavailable);
        assert_eq!(read_summary(Some(&dir)), unavailable);
        fs::write(&path, b"{").unwrap();
        assert_eq!(read_summary(Some(&path)), unavailable);

        let mut bytes = serde_json::to_vec(&summary_fixture()).unwrap();
        bytes.resize(MAX_SUMMARY_BYTES, b' ');
        fs::write(&path, &bytes).unwrap();
        assert_eq!(read_summary(Some(&path))["available"], true);
        bytes.push(b' ');
        fs::write(&path, &bytes).unwrap();
        assert_eq!(read_summary(Some(&path)), unavailable);
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn rejects_overallocated_bucket_categories_without_consuming_other_unsplit_charges() {
        let mut summary = summary_fixture();
        summary["buckets"][0]["costUsd"] = json!(5.0);
        summary["buckets"][0]["categoryCostUsd"] = json!({
            "input": 2.0, "cacheRead": 1.0, "cacheWrite": 1.0, "output": 2.0
        });
        let mut second = summary["buckets"][0].clone();
        second["provider"] = json!("claude");
        second["costUsd"] = json!(3.0);
        second.as_object_mut().unwrap().remove("categoryCostUsd");
        summary["buckets"].as_array_mut().unwrap().push(second);

        let projected = project_fixture(&summary).unwrap();
        assert_eq!(projected["total_cost_usd"], 8.0);
        assert_eq!(
            projected["cost_by_type"],
            json!({
                "input": 0.0, "cache_read": 0.0, "cache_write": 0.0, "output": 0.0, "unsplit": 8.0
            })
        );
        for (key, expected) in [
            ("processed_tokens", 280),
            ("cached_input_tokens", 120),
            ("uncached_input_tokens", 40),
            ("cache_write_tokens", 40),
            ("output_tokens", 80),
            ("reasoning_tokens", 20),
        ] {
            assert_eq!(projected[key], expected);
        }
    }

    #[test]
    fn credits_valid_partial_category_allocation_and_puts_residual_in_unsplit() {
        let mut summary = summary_fixture();
        summary["buckets"][0]["costUsd"] = json!(5.0);
        summary["buckets"][0]["categoryCostUsd"] = json!({
            "input": 1.5, "cacheRead": 0.5, "cacheWrite": 0.5, "output": 1.0
        });

        let projected = project_fixture(&summary).unwrap();
        assert_eq!(projected["total_cost_usd"], 5.0);
        assert_eq!(
            projected["cost_by_type"],
            json!({
                "input": 1.5, "cache_read": 0.5, "cache_write": 0.5, "output": 1.0, "unsplit": 1.5
            })
        );
    }

    #[test]
    fn unpriced_bucket_handling_stays_unchanged_when_categories_exceed_charge() {
        let mut summary = summary_fixture();
        let bucket = &mut summary["buckets"][0];
        bucket["costSource"] = json!("unpriced");
        bucket["costUsd"] = json!(5.0);
        bucket["categoryCostUsd"] = json!({
            "input": 6.0, "cacheRead": 0.0, "cacheWrite": 0.0, "output": 0.0
        });

        let projected = project_fixture(&summary).unwrap();
        assert_eq!(projected["cost_complete"], false);
        assert_eq!(projected["unpriced_tokens"], 140);
        assert!(projected["total_cost_usd"].is_null());
        assert!(projected["cache_savings_usd"].is_null());
        assert!(projected["cost_by_type"].is_null());
        assert!(projected["priced_cost_usd"].is_null());
        assert!(projected["priced_cost_by_type"].is_null());
    }

    #[test]
    fn unwraps_t3_cache_wrapper_picking_latest_read_at() {
        let mut older = summary_fixture();
        older["readAt"] = json!("2026-12-10T00:00:00Z");
        older["buckets"][0]["costUsd"] = json!(1.0);
        let mut newer = summary_fixture();
        newer["readAt"] = json!("2026-12-12T12:00:00Z");
        newer["sinceDay"] = json!("2026-12-01");
        newer["untilDay"] = json!("2026-12-12");
        newer["buckets"][0]["costUsd"] = json!(9.5);

        let wrapped = json!({
            "version": 1,
            "contractVersion": 6,
            "entries": [
                { "key": "old", "summary": older },
                { "key": "new", "summary": newer }
            ]
        });
        let projected = project_fixture(&wrapped).unwrap();
        assert_eq!(projected["total_cost_usd"], 9.5);
        assert_eq!(projected["window"]["read_at"], "2026-12-12T12:00:00Z");
        assert_eq!(projected["window"]["since_day"], "2026-12-01");
        assert_eq!(projected["window"]["until_day"], "2026-12-12");
    }

    #[test]
    fn mixed_pricing_exposes_honest_priced_subset_alongside_null_complete_total() {
        let mut summary = summary_fixture();
        let mut unpriced = summary["buckets"][0].clone();
        unpriced["model"] = json!("local/unpriced");
        unpriced["costSource"] = json!("unpriced");
        summary["buckets"].as_array_mut().unwrap().push(unpriced);

        let projected = project_fixture(&summary).unwrap();
        assert_eq!(projected["cost_complete"], false);
        assert!(projected["total_cost_usd"].is_null());
        assert!(projected["cache_savings_usd"].is_null());
        assert!(projected["cost_by_type"].is_null());
        assert_eq!(projected["priced_cost_usd"], 8.0);
        assert_eq!(projected["priced_cache_savings_usd"], 3.0);
        assert_eq!(projected["unpriced_tokens"], 140);
        assert_eq!(projected["unpriced_pct"], 50.0);
        assert_eq!(projected["priced_cost_by_type"]["output"], 4.0);
    }

    #[test]
    fn emits_daily_series_and_range_rollups() {
        let mut summary = summary_fixture();
        summary["buckets"][0]["day"] = json!("2026-12-12");
        let mut mid = summary["buckets"][0].clone();
        mid["day"] = json!("2026-12-01");
        mid["costUsd"] = json!(4.0);
        let mut old = summary["buckets"][0].clone();
        old["day"] = json!("2026-11-01");
        old["costUsd"] = json!(2.0);
        summary["buckets"]
            .as_array_mut()
            .unwrap()
            .extend([mid, old]);

        let projected = project_fixture(&summary).unwrap();
        let daily = projected["daily"].as_array().unwrap();
        assert_eq!(daily.len(), 3);
        assert_eq!(daily[0]["day"], "2026-11-01");
        assert_eq!(daily[2]["day"], "2026-12-12");
        assert_eq!(projected["by_range"]["7d"]["totals"]["total_cost_usd"], 8.0);
        assert_eq!(
            projected["by_range"]["30d"]["totals"]["total_cost_usd"],
            12.0
        );
        assert_eq!(
            projected["by_range"]["all"]["totals"]["total_cost_usd"],
            14.0
        );
        assert!(projected["by_range"].get("24h").is_none());
    }

    #[test]
    fn emits_card_fields_and_keeps_unquoted_ones_unknown() {
        let mut summary = summary_fixture();
        summary["buckets"][0]["records"] = json!(3);
        let projected = project_fixture(&summary).unwrap();
        assert_eq!(projected["records"], 3);
        assert_eq!(projected["unpriced_share"], 0.0);
        assert_eq!(projected["savings_multiplier"], 0.375);
        // Writes happened but no rate table says what they cost.
        assert!(projected["net_cache_savings_usd"].is_null());

        let rates = RateTable::parse(&json!({"example/model-1.2": {
            "input_cost_per_token": 0.1, "output_cost_per_token": 0.1,
            "cache_creation_input_token_cost": 0.125
        }}));
        let bytes = serde_json::to_vec(&summary).unwrap();
        let priced = project(&bytes, Some(&rates)).unwrap();
        assert_eq!(priced["net_cache_savings_usd"], 2.5);

        summary["buckets"][0]
            .as_object_mut()
            .unwrap()
            .remove("records");
        assert!(project_fixture(&summary).unwrap()["records"].is_null());
    }

    #[test]
    fn reprices_one_hour_writes_and_fast_mode() {
        let rates = RateTable::parse(&json!({"example/model-1.2": {
            "input_cost_per_token": 1.0, "output_cost_per_token": 1.0,
            "cache_read_input_token_cost": 0.5,
            "cache_creation_input_token_cost": 1.25,
            "cache_creation_input_token_cost_above_1hr": 2.0,
            "provider_specific_entry": {"fast": 2.0}
        }}));
        let mut summary = summary_fixture();
        summary["buckets"][0]["costSource"] = json!("unpriced");
        let cost = |summary: &Value| {
            let bytes = serde_json::to_vec(summary).unwrap();
            project(&bytes, Some(&rates)).unwrap()["total_cost_usd"]
                .as_f64()
                .unwrap()
        };
        let base = cost(&summary);
        summary["buckets"][0]["totals"]["cacheCreation1hTokens"] = json!(20);
        assert_eq!(cost(&summary) - base, 20.0 * (2.0 - 1.25));
        summary["buckets"][0]["speed"] = json!("fast");
        assert_eq!(cost(&summary), 2.0 * (base + 20.0 * (2.0 - 1.25)));
    }

    #[test]
    fn hourly_buckets_add_rolling_day_and_three_day_histograms() {
        let mut summary = summary_fixture();
        summary["buckets"][0]["day"] = json!("2026-12-12");
        summary["buckets"][0]["hourStart"] = json!("2026-12-12T10:00:00Z");
        let mut old = summary["buckets"][0].clone();
        old["day"] = json!("2026-12-11");
        old["hourStart"] = json!("2026-12-11T10:00:00Z");
        summary["buckets"].as_array_mut().unwrap().push(old);

        let projected = project_fixture(&summary).unwrap();
        assert_eq!(
            projected["by_range"]["24h"]["totals"]["total_cost_usd"],
            8.0
        );
        assert_eq!(
            projected["by_range"]["3d"]["totals"]["total_cost_usd"],
            16.0
        );
        assert_eq!(
            projected["buckets_by_range"]["24h"],
            json!([{
                "start_at": "2026-12-12T10:00:00Z", "provider": "codex",
                "cached_input_tokens": 60, "uncached_input_tokens": 40, "output_tokens": 40
            }])
        );
        assert_eq!(
            projected["buckets_by_range"]["all"][1]["start_at"],
            "2026-12-12"
        );
    }

    #[test]
    fn hit_rate_matches_the_turn_meter_formula() {
        let projected = project_fixture(&summary_fixture()).unwrap();
        assert_eq!(projected["cache_hit_pct"].as_f64(), cache_hit_pct(60, 100));
    }

    #[test]
    fn state_directory_attaches_merged_pr_cost() {
        let dir = storage::tests::temp_root("fw-token-econ-state");
        let path = dir.join("summary.json");
        fs::write(&path, serde_json::to_vec(&summary_fixture()).unwrap()).unwrap();
        let cache = TokenEconomicsCache::spawn(Some(path), None);
        cache.wait_for_idle();
        assert!(cache.snapshot().get("cost_per_merged_pr").is_none());
        cache.set_pr_dir(&dir);
        cache.wait_for_idle();
        assert_eq!(cache.snapshot()["cost_per_merged_pr"]["status"], "no_data");
        drop(cache);
        fs::remove_dir_all(dir).unwrap();
    }
}
