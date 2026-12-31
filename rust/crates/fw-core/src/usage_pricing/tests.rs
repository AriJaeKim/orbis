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
        model_calls: 1,
        ..Default::default()
    };
    close(priced(&table, &u).cost_usd, 0.0725);
    // Combined 120k across 2 calls is ambiguous against the 100k threshold
    // (could be 110k + 10k or 60k + 60k).
    u.model_calls = 2;
    assert!(price_usage(&table, &u, None).is_none());
    u.model_calls = 0;
    assert!(price_usage(&table, &u, None).is_none());
    // When supplied as two individual 60k calls, both stay in the base tier.
    let split = [
        Usage {
            model: "claude",
            uncached_input: 5_000,
            cached_input: 50_000,
            cache_write: 5_000,
            output: 500,
            model_calls: 1,
            ..Default::default()
        },
        Usage {
            model: "claude",
            uncached_input: 5_000,
            cached_input: 50_000,
            cache_write: 5_000,
            output: 500,
            model_calls: 1,
            ..Default::default()
        },
    ];
    close(price_calls(&table, &split, None).unwrap().cost_usd, 0.0375);
    u.model_calls = 1;
    u.cached_input = 80_000;
    close(priced(&table, &u).cost_usd, 0.0355);
    let u = Usage {
        model: "sol",
        speed: Speed::Fast,
        uncached_input: 20_000,
        cached_input: 280_000,
        output: 1_000,
        model_calls: 1,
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
        model: "gemini-helium",
        uncached_input: 1_000_000,
        cached_input: 1_000_000,
        output: 1_000,
        ..Default::default()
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

#[test]
fn nano_usd_has_no_drift_across_100_000_turns() {
    const TURNS: u32 = 100_000;
    let turn = NanoUsd::from_usd(0.1).unwrap();
    let mut exact = NanoUsd::default();
    let mut float = 0.0_f64;
    for _ in 0..TURNS {
        exact = exact.checked_add(turn).unwrap();
        float += 0.1;
    }
    assert_eq!(exact, NanoUsd(10_000_000_000_000));
    assert_eq!(exact.to_usd(), 10_000.0);
    assert_ne!(float, 10_000.0, "the f64 sum this replaces does drift");
}

#[test]
fn nano_usd_rejects_values_it_cannot_hold() {
    for bad in [f64::NAN, f64::INFINITY, 1e30] {
        assert_eq!(NanoUsd::from_usd(bad), None);
    }
    assert_eq!(NanoUsd::from_usd(-0.5), Some(NanoUsd(-500_000_000)));
    assert_eq!(NanoUsd(i128::MAX).checked_add(NanoUsd(1)), None);
}

#[test]
fn cache_hit_pct_is_cached_share_of_all_input() {
    assert_eq!(cache_hit_pct(60, 100), Some(60.0));
    assert_eq!(cache_hit_pct(0, 100), Some(0.0));
    assert_eq!(cache_hit_pct(200, 100), Some(100.0));
    assert_eq!(cache_hit_pct(0, 0), None);
}

#[test]
fn cache_write_premium_needs_a_quoted_write_rate() {
    let table = RateTable::parse(&json!({
        "quoted": {"input_cost_per_token": 1.0, "output_cost_per_token": 1.0,
            "cache_creation_input_token_cost": 1.25,
            "cache_creation_input_token_cost_above_1hr": 2.0},
        "unquoted": {"input_cost_per_token": 1.0, "output_cost_per_token": 1.0}
    }));
    let usage = |model| Usage {
        model,
        cache_write: 8,
        cache_write_1h: 4,
        ..Usage::default()
    };
    // 4 five-minute writes at +0.25 and 4 one-hour writes at +1.0.
    assert_eq!(cache_write_premium_usd(&table, &usage("quoted")), Some(5.0));
    assert_eq!(cache_write_premium_usd(&table, &usage("unquoted")), None);
    assert_eq!(cache_write_premium_usd(&table, &usage("absent")), None);
    let idle = Usage {
        model: "absent",
        ..Usage::default()
    };
    assert_eq!(cache_write_premium_usd(&table, &idle), Some(0.0));
}

#[test]
fn mixed_prompt_tiers_price_per_call_and_suppress_ambiguous_combined_buckets() {
    let table = RateTable::parse(&json!({
        "tiered": {
            "input_cost_per_token": 1e-6,
            "output_cost_per_token": 4e-6,
            "cache_read_input_token_cost": 0.1e-6,
            "cache_creation_input_token_cost": 1.25e-6,
            "cache_creation_input_token_cost_above_1hr": 2e-6,
            "input_cost_per_token_above_100k_tokens": 2e-6,
            "output_cost_per_token_above_100k_tokens": 8e-6,
            "cache_read_input_token_cost_above_100k_tokens": 0.2e-6,
            "cache_creation_input_token_cost_above_100k_tokens": 2.5e-6,
            "cache_creation_input_token_cost_above_1hr_above_100k_tokens": 4e-6
        },
        "flat": {
            "input_cost_per_token": 1e-6,
            "output_cost_per_token": 2e-6
        }
    }));

    // 50k (base $1/M = $0.05) + 150k (high $2/M = $0.30) = $0.35.
    let mixed = [
        Usage {
            model: "tiered",
            uncached_input: 50_000,
            model_calls: 1,
            ..Usage::default()
        },
        Usage {
            model: "tiered",
            uncached_input: 150_000,
            model_calls: 1,
            ..Usage::default()
        },
    ];
    close(price_calls(&table, &mixed, None).unwrap().cost_usd, 0.35);

    // 100k + 100k (both at base threshold, <= 100k) = $0.20.
    let equal = [
        Usage {
            model: "tiered",
            uncached_input: 100_000,
            model_calls: 1,
            ..Usage::default()
        },
        Usage {
            model: "tiered",
            uncached_input: 100_000,
            model_calls: 1,
            ..Usage::default()
        },
    ];
    close(price_calls(&table, &equal, None).unwrap().cost_usd, 0.20);

    // Combined 200k with missing or multi-call count is ambiguous -> None.
    for calls in [0, 2] {
        let combined = Usage {
            model: "tiered",
            uncached_input: 200_000,
            cache_write: 10_000,
            cache_write_1h: 4_000,
            model_calls: calls,
            ..Usage::default()
        };
        assert!(price_usage(&table, &combined, None).is_none());
        assert!(cache_write_premium_usd(&table, &combined).is_none());
    }

    // Combined prompt at or below lowest threshold is unambiguously base tier.
    let small = Usage {
        model: "tiered",
        uncached_input: 80_000,
        model_calls: 0,
        ..Usage::default()
    };
    close(priced(&table, &small).cost_usd, 0.08);

    // Flat quotes remain unambiguous even without model_calls.
    let flat = Usage {
        model: "flat",
        uncached_input: 200_000,
        output: 50_000,
        reasoning: 20_000, // already inside output; must not double-count
        model_calls: 0,
        ..Usage::default()
    };
    close(priced(&table, &flat).cost_usd, 0.30);

    // Reported cost survives ambiguous tier without inventing categories or savings.
    let reported = price_usage(
        &table,
        &Usage {
            model: "tiered",
            uncached_input: 200_000,
            model_calls: 2,
            reported_cost_usd: Some(0.35),
            ..Usage::default()
        },
        None,
    )
    .unwrap();
    close(reported.cost_usd, 0.35);
    assert_eq!(reported.source, CostSource::ProviderReported);
    assert!(reported.categories.is_none());
}
