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
fn suppresses_ambiguous_tiered_buckets_and_prices_per_call_splits() {
    let rates = RateTable::parse(&json!({
        "example/tiered-1": {
            "input_cost_per_token": 1e-6,
            "output_cost_per_token": 2e-6,
            "cache_creation_input_token_cost": 1.25e-6,
            "cache_creation_input_token_cost_above_1hr": 2e-6,
            "input_cost_per_token_above_100k_tokens": 2e-6,
            "output_cost_per_token_above_100k_tokens": 4e-6,
            "cache_creation_input_token_cost_above_100k_tokens": 2.5e-6,
            "cache_creation_input_token_cost_above_1hr_above_100k_tokens": 4e-6
        }
    }));

    // Missing modelCalls on an unpriced tiered bucket with records=2 must stay unknown.
    let mut ambiguous = summary_fixture();
    let bucket = &mut ambiguous["buckets"][0];
    bucket["model"] = json!("example/tiered-1");
    bucket["costSource"] = json!("unpriced");
    bucket["costUsd"] = Value::Null;
    bucket["records"] = json!(2);
    bucket["totals"] = json!({
        "uncachedInputTokens": 180_000,
        "cachedInputTokens": 0,
        "cacheCreationTokens": 20_000,
        "outputTokens": 0,
        "reasoningTokens": 0
    });
    let proj = project(&serde_json::to_vec(&ambiguous).unwrap(), Some(&rates)).unwrap();
    assert_eq!(proj["cost_complete"], false);
    assert!(proj["total_cost_usd"].is_null());
    assert!(proj["net_cache_savings_usd"].is_null());

    // Previously reported tiered bucket preserves reported total while suppressing
    // ambiguous write premium (so net_cache_savings_usd is null).
    ambiguous["buckets"][0]["costSource"] = json!("providerReported");
    ambiguous["buckets"][0]["costUsd"] = json!(0.40);
    ambiguous["buckets"][0]["cacheSavingsUsd"] = json!(0.05);
    let proj = project(&serde_json::to_vec(&ambiguous).unwrap(), Some(&rates)).unwrap();
    assert_eq!(proj["total_cost_usd"], 0.40);
    assert!(proj["net_cache_savings_usd"].is_null());

    // Explicit per-call splits price 50k (base) + 150k (high) = $0.35.
    let mut split = summary_fixture();
    let bucket = &mut split["buckets"][0];
    bucket["model"] = json!("example/tiered-1");
    bucket["costSource"] = json!("unpriced");
    bucket["costUsd"] = Value::Null;
    bucket["totals"] = json!({
        "uncachedInputTokens": 200_000,
        "cachedInputTokens": 0,
        "cacheCreationTokens": 0,
        "outputTokens": 0,
        "reasoningTokens": 0
    });
    bucket["calls"] = json!([
        { "uncachedInputTokens": 50_000 },
        { "uncachedInputTokens": 150_000 }
    ]);
    let proj = project(&serde_json::to_vec(&split).unwrap(), Some(&rates)).unwrap();
    assert_eq!(proj["total_cost_usd"], 0.35);

    // 100k twice stays in base tier = $0.20.
    split["buckets"][0]["calls"] = json!([
        { "uncachedInputTokens": 100_000 },
        { "uncachedInputTokens": 100_000 }
    ]);
    let proj = project(&serde_json::to_vec(&split).unwrap(), Some(&rates)).unwrap();
    assert_eq!(proj["total_cost_usd"], 0.20);
}

#[test]
fn inconsistent_calls_never_fall_back_to_bucket_pricing() {
    let rates = RateTable::parse(&json!({"example/model-1.2": {
        "input_cost_per_token": 1e-6, "output_cost_per_token": 2e-6,
        "cache_read_input_token_cost": 0.5e-6, "cache_creation_input_token_cost": 1.25e-6
    }}));
    let mut value = summary_fixture()["buckets"][0].clone();
    value["costUsd"] = Value::Null;
    value["costSource"] = json!("unpriced");
    value["calls"] = json!([value["totals"]]);
    let mut valid: Bucket = serde_json::from_value(value.clone()).unwrap();
    valid.fill_missing_cost(&rates);
    assert!(valid.cost_usd.is_some());
    for field in ["uncachedInputTokens", "cachedInputTokens", "cacheCreationTokens",
                  "cacheCreation1hTokens", "outputTokens", "reasoningTokens", "modelCalls"] {
        let mut bad = value.clone();
        if field == "modelCalls" {
            bad[field] = json!(2);
        } else {
            bad["calls"][0][field] = json!(1);
        }
        let mut bucket: Bucket = serde_json::from_value(bad).unwrap();
        bucket.fill_missing_cost(&rates);
        bucket.fill_write_premium(Some(&rates));
        assert!(bucket.cost_usd.is_none() && bucket.write_premium_usd.is_none(), "{field}");
    }
}

#[test]
fn validated_calls_without_writes_keep_savings_without_rates() {
    let mut summary = summary_fixture();
    let bucket = &mut summary["buckets"][0];
    bucket["totals"]["cacheCreationTokens"] = json!(0);
    bucket["calls"] = json!([bucket["totals"]]);
    assert_eq!(project_fixture(&summary).unwrap()["net_cache_savings_usd"], 3.0);
}

#[test]
fn the_heartbeat_waits_for_its_cadence_but_an_on_demand_refresh_does_not() {
    use std::time::{Duration, Instant};
    let dir = storage::tests::temp_root("fw-token-economics-gate");
    let path = dir.join("summary.json");
    let valid = serde_json::to_vec(&summary_fixture()).unwrap();
    fs::write(&path, &valid).unwrap();
    let cache = TokenEconomicsCache::spawn(Some(path.clone()), None);
    // The summary sits in the state directory here, so no watch is armed on any platform.
    cache.set_pr_dir(&dir, |_| Vec::new());
    let available = || {
        cache.wait_for_idle();
        cache.snapshot()["available"] == true
    };
    assert!(available());

    let start = Instant::now();
    assert!(cache.heartbeat_refresh(start));
    assert!(available());
    fs::write(&path, b"{corrupt").unwrap();
    assert!(!cache.heartbeat_refresh(start + Duration::from_secs(1)));
    assert!(available(), "a gated beat does not probe");
    cache.trigger_refresh();
    assert!(!available(), "an on-demand refresh probes at once");

    fs::write(&path, &valid).unwrap();
    assert!(cache.heartbeat_refresh(start + Duration::from_secs(61)));
    assert!(available());

    drop(cache);
    fs::remove_dir_all(dir).unwrap();
}
