//! Merge transcript usage reported by multiple environments.
//!
//! Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.).

#![forbid(unsafe_code)]

use chrono::{DateTime, NaiveDate, Utc};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, HashMap, HashSet, hash_map::Entry},
    hash::Hash,
};

pub const USAGE_MERGE_COMPATIBLE_SINCE: u32 = 4;
pub const USAGE_CONTRACT_VERSION: u32 = 6;

#[derive(Debug, Clone)]
pub struct UsageSourceFingerprint {
    pub host_id: String,
    pub provider: String,
    pub resolved_home_path: String,
    pub volume_id: String,
    /// Opaque directory identity shared by the native and mounted views.
    pub physical_source_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum UsageSourceStatus {
    Missing,
    Failed,
    Partial,
    Complete,
}

#[derive(Debug, Clone)]
pub struct UsageSource {
    pub fingerprint: UsageSourceFingerprint,
    pub status: UsageSourceStatus,
    /// Count once per directory, since sessions can span days and models.
    pub distinct_sessions: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageModelSelector {
    pub provider: Option<String>,
    pub model: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UsageModelFilter {
    pub include: Option<Vec<UsageModelSelector>>,
    pub exclude: Vec<UsageModelSelector>,
}

#[derive(Debug, Clone)]
pub struct EnvironmentUsage {
    pub environment_id: String,
    pub label: String,
    pub contract_version: u32,
    pub read_at: DateTime<Utc>,
    pub time_zone: String,
    pub model_filter: Option<UsageModelFilter>,
    pub sources: Vec<UsageSource>,
    pub buckets: Vec<UsageBucket>,
}

#[derive(Debug, Clone)]
pub struct UsageBucket {
    pub provider: String,
    /// May be omitted for legacy summaries with a single source for this provider.
    pub source_path: Option<String>,
    pub model: String,
    pub day: NaiveDate,
    pub hour_start: Option<DateTime<Utc>>,
    pub totals: UsageTotals,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UsageTokens {
    pub uncached_input: u64,
    pub cached_input: u64,
    pub cache_creation: u64,
    pub output: u64,
    /// Already included in output.
    pub reasoning: u64,
}

impl UsageTokens {
    pub fn total(self) -> u64 {
        self.uncached_input
            .saturating_add(self.cached_input)
            .saturating_add(self.cache_creation)
            .saturating_add(self.output)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct UsageTotals {
    pub tokens: UsageTokens,
    pub records: u64,
    /// Complete cost in USD, or `None` if any contributing bucket has unknown cost.
    /// Empty aggregates also have unknown cost.
    pub cost_usd: Option<f64>,
}

impl UsageTotals {
    fn add(&mut self, other: Self) {
        self.tokens.uncached_input = self
            .tokens
            .uncached_input
            .saturating_add(other.tokens.uncached_input);
        self.tokens.cached_input = self
            .tokens
            .cached_input
            .saturating_add(other.tokens.cached_input);
        self.tokens.cache_creation = self
            .tokens
            .cache_creation
            .saturating_add(other.tokens.cache_creation);
        self.tokens.output = self.tokens.output.saturating_add(other.tokens.output);
        self.tokens.reasoning = self.tokens.reasoning.saturating_add(other.tokens.reasoning);
        self.records = self.records.saturating_add(other.records);
        self.cost_usd = self
            .cost_usd
            .zip(other.cost_usd)
            .and_then(|(left, right)| valid_cost(left + right));
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateSource {
    pub environment_id: String,
    pub label: String,
    pub resolved_home_path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContractMismatchDirection {
    ServerBehind,
    ClientBehind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContractMismatch {
    pub environment_id: String,
    pub contract_version: u32,
    pub direction: ContractMismatchDirection,
}

#[derive(Debug, Default, PartialEq)]
pub struct MergedUsage {
    pub totals: UsageTotals,
    pub sessions: u64,
    pub sessions_by_provider: BTreeMap<String, u64>,
    pub by_provider: BTreeMap<String, UsageTotals>,
    /// Keyed by (provider, model).
    pub by_model: BTreeMap<(String, String), UsageTotals>,
    pub daily: BTreeMap<NaiveDate, UsageTotals>,
    pub hourly: BTreeMap<DateTime<Utc>, UsageTotals>,
    pub duplicate_sources: Vec<DuplicateSource>,
    pub contributing_environments: Vec<String>,
    pub contract_mismatches: Vec<ContractMismatch>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum SourceKey<'a> {
    Legacy {
        host: &'a str,
        provider: &'a str,
        path: &'a str,
        volume: &'a str,
    },
    Physical {
        provider: &'a str,
        id: &'a str,
    },
}

impl<'a> SourceKey<'a> {
    fn legacy(fingerprint: &'a UsageSourceFingerprint) -> Self {
        Self::Legacy {
            host: &fingerprint.host_id,
            provider: &fingerprint.provider,
            path: &fingerprint.resolved_home_path,
            volume: &fingerprint.volume_id,
        }
    }
}

#[derive(Default)]
struct SourceIdentity<'a> {
    parent: HashMap<SourceKey<'a>, SourceKey<'a>>,
}

impl<'a> SourceIdentity<'a> {
    fn root(&mut self, key: SourceKey<'a>) -> SourceKey<'a> {
        let mut root = key;
        while let Some(&parent) = self.parent.get(&root) {
            root = parent;
        }
        // Compress paths iteratively so long chains of aliases cannot exhaust the stack.
        let mut node = key;
        while node != root {
            node = self
                .parent
                .insert(node, root)
                .expect("non-root key has a parent");
        }
        root
    }

    fn connect(&mut self, fingerprint: &'a UsageSourceFingerprint) {
        if let Some(id) = fingerprint
            .physical_source_id
            .as_deref()
            .filter(|id| !id.trim().is_empty())
        {
            let legacy = self.root(SourceKey::legacy(fingerprint));
            let physical = self.root(SourceKey::Physical {
                provider: &fingerprint.provider,
                id,
            });
            if legacy != physical {
                self.parent.insert(legacy, physical);
            }
        }
    }
}

struct Scan<'a> {
    environment_index: usize,
    source: &'a UsageSource,
    buckets: Vec<&'a UsageBucket>,
}

fn mark_source<K: Eq + Hash>(sources: &mut HashMap<K, Option<usize>>, key: K, index: usize) {
    sources
        .entry(key)
        .and_modify(|source| *source = None)
        .or_insert(Some(index));
}

fn scans_for(environment_index: usize, environment: &EnvironmentUsage) -> Vec<Scan<'_>> {
    let mut by_path = HashMap::new();
    let mut by_provider = HashMap::new();
    let mut scans = Vec::new();
    for source in &environment.sources {
        let provider = source.fingerprint.provider.as_str();
        let path = source.fingerprint.resolved_home_path.as_str();
        mark_source(&mut by_path, (provider, path), scans.len());
        mark_source(&mut by_provider, provider, scans.len());
        scans.push(Scan {
            environment_index,
            source,
            buckets: Vec::new(),
        });
    }
    for bucket in &environment.buckets {
        let provider = bucket.provider.as_str();
        let source = match bucket.source_path.as_deref() {
            Some(path) => by_path.get(&(provider, path)),
            None => by_provider.get(provider),
        };
        if let Some(Some(index)) = source {
            scans[*index].buckets.push(bucket);
        }
    }
    scans.retain(|scan| scan.source.status != UsageSourceStatus::Missing);
    scans
}

#[derive(Default)]
struct CoveredHours {
    whole_day: bool,
    hours: HashSet<DateTime<Utc>>,
}

impl CoveredHours {
    fn claim(&mut self, hour: Option<DateTime<Utc>>) -> bool {
        match hour {
            Some(hour) => !self.whole_day && self.hours.insert(hour),
            None if !self.whole_day && self.hours.is_empty() => {
                self.whole_day = true;
                true
            }
            None => false,
        }
    }
}

struct ClaimedSource<'a> {
    owner: usize,
    sessions: u64,
    coverage: Option<HashMap<(NaiveDate, &'a str), CoveredHours>>,
}

fn valid_cost(cost: f64) -> Option<f64> {
    (cost.is_finite() && cost >= 0.0).then_some(cost)
}

fn accumulate<K: Ord>(map: &mut BTreeMap<K, UsageTotals>, key: K, totals: UsageTotals) {
    map.entry(key)
        .and_modify(|current| current.add(totals))
        .or_insert(totals);
}

impl MergedUsage {
    fn add_bucket(&mut self, bucket: &UsageBucket) {
        let mut totals = bucket.totals;
        totals.cost_usd = totals.cost_usd.and_then(valid_cost);
        accumulate(&mut self.by_provider, bucket.provider.clone(), totals);
        accumulate(
            &mut self.by_model,
            (bucket.provider.clone(), bucket.model.clone()),
            totals,
        );
        accumulate(&mut self.daily, bucket.day, totals);
        if let Some(hour) = bucket.hour_start {
            accumulate(&mut self.hourly, hour, totals);
        }
    }
}

/// Merge compatible, decoded summaries. Providers and paths are opaque identifiers.
/// Prefer complete scans, then newest reads, then environment ID to break ties.
/// A newer partial scan can supply uncovered cells from the same filter and time zone.
/// Buckets without a unique source are ignored. Each scan must have non-overlapping
/// buckets for its source. Integer counters saturate at `u64::MAX`.
pub fn merge_usage(
    environments: &[EnvironmentUsage],
    expected_contract_version: u32,
) -> MergedUsage {
    let mut merged = MergedUsage::default();
    let mut identity = SourceIdentity::default();
    let mut scans = Vec::new();
    for (index, environment) in environments.iter().enumerate() {
        let version = environment.contract_version;
        if !(USAGE_MERGE_COMPATIBLE_SINCE..=expected_contract_version).contains(&version) {
            merged.contract_mismatches.push(ContractMismatch {
                environment_id: environment.environment_id.clone(),
                contract_version: version,
                direction: if version > expected_contract_version {
                    ContractMismatchDirection::ClientBehind
                } else {
                    ContractMismatchDirection::ServerBehind
                },
            });
            continue;
        }
        for source in &environment.sources {
            identity.connect(&source.fingerprint);
        }
        scans.extend(scans_for(index, environment));
    }
    scans.sort_by_key(|scan| {
        let environment = &environments[scan.environment_index];
        (
            Reverse(scan.source.status),
            Reverse(environment.read_at),
            &environment.environment_id,
        )
    });

    let mut claims: HashMap<_, ClaimedSource<'_>> = HashMap::new();
    let mut contributed = vec![false; environments.len()];
    for (index, scan) in scans.iter().enumerate() {
        let environment = &environments[scan.environment_index];
        let fingerprint = &scan.source.fingerprint;
        let key = identity.root(SourceKey::legacy(fingerprint));
        let claim = match claims.entry(key) {
            Entry::Vacant(entry) => {
                entry.insert(ClaimedSource {
                    owner: index,
                    sessions: scan.source.distinct_sessions,
                    coverage: None,
                });
                for bucket in &scan.buckets {
                    merged.add_bucket(bucket);
                    contributed[scan.environment_index] = true;
                }
                continue;
            }
            Entry::Occupied(entry) => entry.into_mut(),
        };

        merged.duplicate_sources.push(DuplicateSource {
            environment_id: environment.environment_id.clone(),
            label: environment.label.clone(),
            resolved_home_path: fingerprint.resolved_home_path.clone(),
        });
        let owner = &scans[claim.owner];
        let owner_environment = &environments[owner.environment_index];
        if owner.source.status != UsageSourceStatus::Complete
            || scan.source.status != UsageSourceStatus::Partial
            || environment.read_at <= owner_environment.read_at
            || environment.time_zone != owner_environment.time_zone
            || environment.model_filter != owner_environment.model_filter
        {
            continue;
        }
        let coverage = claim.coverage.get_or_insert_with(|| {
            let mut coverage = HashMap::<_, CoveredHours>::new();
            for bucket in &owner.buckets {
                coverage
                    .entry((bucket.day, bucket.model.as_str()))
                    .or_default()
                    .claim(bucket.hour_start);
            }
            coverage
        });
        for bucket in &scan.buckets {
            if coverage
                .entry((bucket.day, bucket.model.as_str()))
                .or_default()
                .claim(bucket.hour_start)
            {
                merged.add_bucket(bucket);
                contributed[scan.environment_index] = true;
                claim.sessions = claim.sessions.max(scan.source.distinct_sessions);
            }
        }
    }

    for claim in claims.values() {
        let provider = &scans[claim.owner].source.fingerprint.provider;
        let provider_sessions = merged
            .sessions_by_provider
            .entry(provider.clone())
            .or_default();
        *provider_sessions = provider_sessions.saturating_add(claim.sessions);
        merged.sessions = merged.sessions.saturating_add(claim.sessions);
    }
    merged.totals = merged
        .by_provider
        .values()
        .copied()
        .reduce(|mut total, provider| {
            total.add(provider);
            total
        })
        .unwrap_or_default();
    merged.contributing_environments = environments
        .iter()
        .zip(contributed)
        .filter(|(_, contributed)| *contributed)
        .map(|(environment, _)| environment.environment_id.clone())
        .collect();
    merged
}
