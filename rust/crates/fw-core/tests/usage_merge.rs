//! Usage merge tests.
//!
//! Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.).

use chrono::{DateTime, NaiveDate, Utc};
use fw_core::usage_merge::*;

const FIRST_DAY: &str = "2026-08-07";
const NEXT_DAY: &str = "2026-08-08";
const CLAUDE: &str = "claude";
const CODEX: &str = "codex";
const MODEL: &str = "fable";
const SHARED: &str = "/shared";
const SCAN_COST: f64 = 10.0;
const SCAN_RECORDS: u64 = 5;
const SCAN_SESSIONS: u64 = 1;

fn time(value: &str) -> DateTime<Utc> {
    value.parse().unwrap()
}

fn day(value: &str) -> NaiveDate {
    value.parse().unwrap()
}

fn source(provider: &str, path: &str) -> UsageSource {
    UsageSource {
        fingerprint: UsageSourceFingerprint {
            host_id: "host".into(),
            provider: provider.into(),
            resolved_home_path: path.into(),
            volume_id: "volume-a".into(),
            physical_source_id: None,
        },
        status: UsageSourceStatus::Complete,
        distinct_sessions: SCAN_SESSIONS,
    }
}

fn bucket(provider: &str, path: Option<&str>, cost_usd: Option<f64>) -> UsageBucket {
    UsageBucket {
        provider: provider.into(),
        source_path: path.map(str::to_owned),
        model: MODEL.into(),
        day: day(FIRST_DAY),
        hour_start: None,
        totals: UsageTotals {
            tokens: UsageTokens {
                uncached_input: 100,
                cached_input: 1_000,
                cache_creation: 10,
                output: 50,
                reasoning: 20,
            },
            records: SCAN_RECORDS,
            cost_usd,
        },
    }
}

fn environment(id: &str, sources: Vec<UsageSource>, buckets: Vec<UsageBucket>) -> EnvironmentUsage {
    EnvironmentUsage {
        environment_id: id.into(),
        label: id.into(),
        contract_version: USAGE_CONTRACT_VERSION,
        read_at: time("2026-08-07T00:00:00Z"),
        time_zone: "UTC".into(),
        model_filter: None,
        sources,
        buckets,
    }
}

fn shared(id: &str, cost: f64) -> EnvironmentUsage {
    environment(
        id,
        vec![source(CLAUDE, SHARED)],
        vec![bucket(CLAUDE, None, Some(cost))],
    )
}

fn merge(environments: &[EnvironmentUsage]) -> MergedUsage {
    merge_usage(environments, USAGE_CONTRACT_VERSION)
}

#[test]
fn usage_merge_counts_shared_directory_once_and_breaks_ties_by_environment_id() {
    let merged = merge(&[shared("env-b", SCAN_COST), shared("env-a", SCAN_COST)]);
    assert_eq!(merged.totals.cost_usd, Some(SCAN_COST));
    assert_eq!(merged.totals.records, SCAN_RECORDS);
    assert_eq!(merged.totals.tokens.total(), 1_160);
    assert_eq!(merged.totals.tokens.reasoning, 20);
    assert_eq!(merged.sessions, SCAN_SESSIONS);
    assert_eq!(merged.duplicate_sources.len(), 1);
    assert_eq!(merged.duplicate_sources[0].environment_id, "env-b");
    assert_eq!(merged.contributing_environments, ["env-a"]);
}

#[test]
fn usage_merge_keeps_other_providers_and_separates_identically_named_models() {
    let mut second = shared("env-b", SCAN_COST);
    second.sources.push(source(CODEX, "/codex"));
    second.buckets.push(bucket(CODEX, None, Some(4.0)));
    let merged = merge(&[shared("env-a", SCAN_COST), second]);
    assert_eq!(merged.totals.cost_usd, Some(14.0));
    assert_eq!(merged.sessions, 2);
    assert_eq!(merged.sessions_by_provider[CLAUDE], 1);
    assert_eq!(merged.sessions_by_provider[CODEX], 1);
    assert_eq!(merged.by_provider[CODEX].cost_usd, Some(4.0));
    assert_eq!(
        merged.by_model[&(CLAUDE.into(), MODEL.into())].cost_usd,
        Some(SCAN_COST)
    );
    assert_eq!(
        merged.by_model[&(CODEX.into(), MODEL.into())].cost_usd,
        Some(4.0)
    );
}

#[test]
fn usage_merge_keeps_each_environments_unique_directory() {
    let scan = |id, path, cost| {
        environment(
            id,
            vec![source(CLAUDE, SHARED), source(CLAUDE, path)],
            vec![
                bucket(CLAUDE, Some(SHARED), Some(SCAN_COST)),
                bucket(CLAUDE, Some(path), Some(cost)),
            ],
        )
    };
    let merged = merge(&[scan("env-a", "/a", 2.0), scan("env-b", "/b", 3.0)]);
    assert_eq!(merged.totals.cost_usd, Some(15.0));
    assert_eq!(merged.daily[&day(FIRST_DAY)], merged.totals);
    assert_eq!(merged.sessions, 3);
    assert_eq!(merged.contributing_environments, ["env-a", "env-b"]);
}

#[test]
fn usage_merge_prefers_newest_complete_scan_regardless_of_input_order() {
    let old = shared("old", 4.0);
    let mut new = shared("new", SCAN_COST);
    new.read_at = time("2026-08-07T01:00:00Z");
    for order in [[old.clone(), new.clone()], [new, old]] {
        let merged = merge(&order);
        assert_eq!(merged.totals.cost_usd, Some(SCAN_COST));
        assert_eq!(merged.contributing_environments, ["new"]);
        assert_eq!(merged.duplicate_sources[0].resolved_home_path, SHARED);
    }
}

#[test]
fn usage_merge_prefers_complete_scans_and_keeps_partial_when_alone() {
    let complete = shared("old", SCAN_COST);
    let mut partial = shared("new", 4.0);
    partial.read_at = time("2026-08-07T01:00:00Z");
    partial.sources[0].status = UsageSourceStatus::Partial;
    for order in [
        [partial.clone(), complete.clone()],
        [complete, partial.clone()],
    ] {
        let merged = merge(&order);
        assert_eq!(merged.totals.cost_usd, Some(SCAN_COST));
        assert_eq!(merged.contributing_environments, ["old"]);
        assert_eq!(merged.duplicate_sources[0].environment_id, "new");
    }
    assert_eq!(merge(&[partial]).totals.cost_usd, Some(4.0));
}

#[test]
fn usage_merge_keeps_newer_partial_cells_once_and_respects_filter_and_zone() {
    let mut complete = shared("old", SCAN_COST);
    complete.contract_version = USAGE_MERGE_COMPATIBLE_SINCE;
    let mut partial = shared("new", 4.0);
    partial.read_at = time("2026-08-08T01:00:00Z");
    partial.sources[0].status = UsageSourceStatus::Partial;
    partial.sources[0].distinct_sessions = 2;
    let mut next = bucket(CLAUDE, Some(SHARED), Some(3.0));
    next.day = day(NEXT_DAY);
    next.totals.records = 1;
    partial.buckets.push(next);
    let mut overlap = partial.clone();
    overlap.environment_id = "other-partial".into();
    overlap.sources[0].distinct_sessions = 8;
    for order in [
        [complete.clone(), overlap.clone(), partial.clone()],
        [partial.clone(), overlap, complete.clone()],
    ] {
        let merged = merge(&order);
        assert_eq!(merged.totals.cost_usd, Some(13.0));
        assert_eq!(merged.totals.records, 6);
        assert_eq!(merged.sessions, 2);
        assert_eq!(merged.daily[&day(FIRST_DAY)].cost_usd, Some(10.0));
        assert_eq!(merged.daily[&day(NEXT_DAY)].cost_usd, Some(3.0));
        let expected: Vec<_> = order
            .iter()
            .filter(|entry| entry.environment_id != "other-partial")
            .map(|entry| entry.environment_id.as_str())
            .collect();
        assert_eq!(merged.contributing_environments, expected);
    }

    let mut filtered = partial.clone();
    filtered.model_filter = Some(UsageModelFilter {
        exclude: vec![UsageModelSelector {
            provider: None,
            model: MODEL.into(),
        }],
        ..UsageModelFilter::default()
    });
    partial.time_zone = "America/Los_Angeles".into();
    let merged = merge(&[complete, filtered, partial]);
    assert_eq!(merged.totals.cost_usd, Some(SCAN_COST));
    assert_eq!(merged.sessions, SCAN_SESSIONS);
}

#[test]
fn usage_merge_distinguishes_colliding_host_and_path_on_different_volumes() {
    let mut second = shared("env-b", SCAN_COST);
    second.sources[0].fingerprint.volume_id = "volume-b".into();
    let merged = merge(&[shared("env-a", SCAN_COST), second]);
    assert_eq!(merged.totals.cost_usd, Some(20.0));
    assert!(merged.duplicate_sources.is_empty());
}

#[test]
fn usage_merge_deduplicates_native_wsl_and_network_scans_from_either_side() {
    const WINDOWS_PATH: &str = r"C:\transcripts\claude\projects";
    const WSL_PATH: &str = "/mnt/c/transcripts/claude/projects";
    const NETWORK_PATH: &str = "/mnt/transcripts/projects";
    const PHYSICAL_ID: &str = "physical-claude-projects";
    let scan = |id, host: &str, path, volume: &str, records| {
        let mut root = source(CLAUDE, path);
        root.fingerprint.host_id = host.into();
        root.fingerprint.volume_id = volume.into();
        root.fingerprint.physical_source_id = Some(PHYSICAL_ID.into());
        root.distinct_sessions = 142;
        let mut usage = bucket(CLAUDE, Some(path), Some(SCAN_COST));
        usage.totals.records = records;
        environment(id, vec![root], vec![usage])
    };
    let native = scan("windows", "MainPC", WINDOWS_PATH, "ntfs", 22_433);
    let wsl = scan("wsl", "MainPC", WSL_PATH, "drvfs", 22_432);
    let network = scan("network", "RemoteHost", NETWORK_PATH, "nfs", 22_430);
    for winner in [0, 1, 2] {
        let mut scans = [native.clone(), wsl.clone(), network.clone()];
        scans[winner].read_at = time("2026-08-07T00:05:00Z");
        let merged = merge(&scans);
        assert_eq!(merged.sessions, 142);
        assert_eq!(
            merged.totals.records,
            scans[winner].buckets[0].totals.records
        );
        assert_eq!(merged.totals.cost_usd, Some(SCAN_COST));
        assert_eq!(merged.duplicate_sources.len(), 2);
        assert_eq!(
            merged.contributing_environments,
            [scans[winner].environment_id.as_str()]
        );
    }
}

#[test]
fn usage_merge_connects_transitive_aliases_and_counts_only_one_mount_per_environment() {
    let mut environment = shared("one-environment", SCAN_COST);
    environment.buckets[0].source_path = Some(SHARED.into());
    environment.sources[0].fingerprint.physical_source_id = Some("physical-a".into());
    let mut bridge = shared("bridge", SCAN_COST);
    bridge.sources[0].fingerprint.physical_source_id = Some("physical-b".into());
    let mut mounted = source(CLAUDE, "/mount");
    mounted.fingerprint.physical_source_id = Some("physical-b".into());
    environment.sources.push(mounted);
    environment
        .buckets
        .push(bucket(CLAUDE, Some("/mount"), Some(SCAN_COST)));
    bridge.sources[0].status = UsageSourceStatus::Partial;
    let merged = merge(&[environment, bridge]);
    assert_eq!(merged.totals.cost_usd, Some(SCAN_COST));
    assert_eq!(merged.sessions, SCAN_SESSIONS);
    assert_eq!(merged.duplicate_sources.len(), 2);
    assert_eq!(merged.contributing_environments, ["one-environment"]);
}

#[test]
fn usage_merge_propagates_unknown_cost_but_keeps_explicit_free_usage() {
    let mut unknown = shared("unknown", SCAN_COST);
    unknown.buckets[0].totals.cost_usd = None;
    let only_unknown = merge(&[unknown.clone()]);
    assert_eq!(only_unknown.totals.cost_usd, None);
    assert_eq!(only_unknown.daily[&day(FIRST_DAY)].cost_usd, None);
    assert_eq!(
        only_unknown.by_model[&(CLAUDE.into(), MODEL.into())].cost_usd,
        None
    );

    let mut priced = shared("priced", SCAN_COST);
    priced.sources[0].fingerprint.volume_id = "other-volume".into();
    let free = environment(
        "free",
        vec![source(CODEX, "/codex")],
        vec![bucket(CODEX, None, Some(0.0))],
    );
    let merged = merge(&[priced, free, unknown]);
    assert_eq!(merged.totals.cost_usd, None);
    assert_eq!(merged.totals.records, 3 * SCAN_RECORDS);
    assert_eq!(merged.totals.tokens.total(), 3 * 1_160);
    assert_eq!(merged.daily[&day(FIRST_DAY)].cost_usd, None);
    assert_eq!(merged.by_provider[CLAUDE].cost_usd, None);
    assert_eq!(
        merged.by_model[&(CLAUDE.into(), MODEL.into())].cost_usd,
        None
    );
    assert_eq!(
        merged.by_model[&(CODEX.into(), MODEL.into())].cost_usd,
        Some(0.0)
    );
    assert_eq!(merge(&[]).totals.cost_usd, None);
}

#[test]
fn usage_merge_discarded_duplicate_cost_does_not_affect_the_owner() {
    let mut unknown = shared("older-duplicate", SCAN_COST);
    unknown.buckets[0].totals.cost_usd = None;
    let mut known = shared("newer", SCAN_COST);
    known.read_at = time("2026-08-07T01:00:00Z");
    let merged = merge(&[unknown, known]);
    assert_eq!(merged.totals.cost_usd, Some(SCAN_COST));
    assert_eq!(merged.totals.records, SCAN_RECORDS);
}

#[test]
fn usage_merge_ignores_incompatible_summaries_before_resolving_source_identity() {
    let mut old = shared("old", 99.0);
    old.contract_version = USAGE_MERGE_COMPATIBLE_SINCE - 1;
    let mut future = shared("future", 99.0);
    future.contract_version = USAGE_CONTRACT_VERSION + 1;
    let merged = merge(&[old, future, shared("compatible", SCAN_COST)]);
    assert_eq!(merged.totals.cost_usd, Some(SCAN_COST));
    assert!(merged.duplicate_sources.is_empty());
    assert_eq!(merged.contract_mismatches.len(), 2);
    assert_eq!(
        merged.contract_mismatches[0].direction,
        ContractMismatchDirection::ServerBehind
    );
    assert_eq!(
        merged.contract_mismatches[1].direction,
        ContractMismatchDirection::ClientBehind
    );
}

#[test]
fn usage_merge_drops_unattributable_buckets_and_missing_sources() {
    let mut scan = shared("local", 99.0);
    scan.sources.push(source(CLAUDE, "/second"));
    let mut missing = source(CODEX, "/missing");
    missing.status = UsageSourceStatus::Missing;
    scan.sources.push(missing);
    scan.buckets.extend([
        bucket(CLAUDE, Some("/second"), Some(SCAN_COST)),
        bucket(CLAUDE, Some("/unregistered"), Some(99.0)),
        bucket(CODEX, Some("/missing"), Some(99.0)),
        bucket("unregistered-provider", None, Some(99.0)),
    ]);
    let merged = merge(&[scan]);
    assert_eq!(merged.totals.cost_usd, Some(SCAN_COST));
    assert_eq!(merged.sessions, 2);
}

#[test]
fn usage_merge_avoids_overlap_between_daily_and_hourly_scans() {
    let mut complete = shared("complete", SCAN_COST);
    complete.buckets[0].hour_start = Some(time("2026-08-07T00:00:00Z"));
    let mut partial = shared("partial", 99.0);
    partial.sources[0].status = UsageSourceStatus::Partial;
    partial.read_at = time("2026-08-07T02:00:00Z");
    let mut hourly = bucket(CLAUDE, None, Some(2.0));
    hourly.hour_start = Some(time("2026-08-07T01:00:00Z"));
    partial.buckets.push(hourly);
    let merged = merge(&[complete, partial]);
    assert_eq!(merged.totals.cost_usd, Some(12.0));
    assert_eq!(merged.hourly.len(), 2);
    assert_eq!(merged.daily[&day(FIRST_DAY)].cost_usd, Some(12.0));
}
