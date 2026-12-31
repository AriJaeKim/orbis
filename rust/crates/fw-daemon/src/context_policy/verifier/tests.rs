use super::*;

fn warm() -> Observation {
    let mut x = Observation::new(
        "claudeAgent".into(),
        "claude-opus-5-6".into(),
        200_000,
        125_000,
    );
    x.cache_state = "warm".into();
    x.bookmark_unavailable = false;
    x
}

fn decide(x: &Observation, armed: bool, prior: u32) -> ThreadLifecycleEvaluation {
    evaluate(
        x,
        &ContextPolicy::default(),
        &ThreadRuntime {
            hysteresis_armed: armed,
            prior_compactions: prior,
            ..Default::default()
        },
    )
    .unwrap()
}

#[test]
fn gemini_aliases_share_verifier_and_ceiling_blockers() {
    let mut x = Observation::new("gemini".into(), "gemini-4-neon".into(), 400_000, 390_000);
    x.mid_tool_chain = true;
    let expected = decide(&x, true, 0);
    assert!(
        expected
            .reason_codes
            .iter()
            .any(|s| s == "blocked_at_ceiling")
    );
    for provider in ["gemini", "antigravity", "agy"] {
        x.provider = provider.into();
        assert!(supported(&x, x.context_window));
        assert_eq!(
            serde_json::json!(decide(&x, true, 0)),
            serde_json::json!(expected)
        );
    }
}

#[test]
fn clear_limit_triggers_verified_clear_before_compact_backstop() {
    let mut x = warm();
    // Below Claude 120K clear limit -> Defer.
    x.current_tokens = 119_999;
    let below = decide(&x, true, 0);
    assert_eq!(below.decision, Defer);
    assert_eq!(below.reason_codes, ["below_trigger"]);
    assert_eq!(
        (
            below.ideal_trigger_tokens,
            below.hard_clear_tokens,
            below.rearm_tokens
        ),
        (175_000, 120_000, 105_000)
    );

    // At Claude 120K clear limit -> ClearBookmarkRestore requiring snapshot + SHA verification.
    x.current_tokens = 120_000;
    let at_clear = decide(&x, true, 0);
    assert_eq!(at_clear.decision, ClearBookmarkRestore);
    assert!(at_clear.require_bookmark_verified);
    assert!(at_clear.next_armed);
    assert!(at_clear.reason_codes.iter().any(|r| r == "clear_limit"));

    // Rearm check below rearm watermark (105K).
    x.current_tokens = 105_001;
    assert!(!decide(&x, false, 1).next_armed);
    x.current_tokens = 105_000;
    let rearmed = decide(&x, false, 1);
    assert!(rearmed.next_armed && !rearmed.trigger_hit);
    assert_eq!(rearmed.reason_codes, ["below_trigger", "rearmed"]);
}

#[test]
fn missing_bookmark_or_blocker_never_produces_compact_below_backstop() {
    for blocker in [
        "bookmark_unavailable",
        "active_uncommitted_edit",
        "mid_tool_chain",
        "live_subagent_wait",
        "restore_too_large",
    ] {
        let mut raw = serde_json::json!(warm());
        // 150K is above Claude 120K clear limit, strictly below 175K compact backstop.
        raw["current_tokens"] = serde_json::json!(150_000);
        if blocker == "restore_too_large" {
            raw["bookmark_tokens"] = serde_json::json!(115_000);
        } else {
            raw[blocker] = serde_json::json!(true);
        }
        let x: Observation = serde_json::from_value(raw).unwrap();
        let res = decide(&x, true, 0);
        assert_eq!(res.decision, Defer, "blocker={blocker}: {res:?}");
        assert!(res.reason_codes.contains(&blocker.to_string()));
        assert!(!res.require_bookmark_verified);
    }
}

#[test]
fn compact_fires_only_at_backstop_with_verified_snapshot_or_alert_on_failure() {
    // 1. At backstop (175K) with clear blocked by active edit (snapshot available):
    // Compact fires with require_bookmark_verified = true.
    let mut x = warm();
    x.current_tokens = 175_000;
    x.active_uncommitted_edit = true;
    x.bookmark_unavailable = false;
    let verified_backstop = decide(&x, true, 0);
    assert_eq!(verified_backstop.decision, Compact);
    assert!(verified_backstop.require_bookmark_verified);
    assert!(!verified_backstop.next_armed);
    assert!(verified_backstop
        .reason_codes
        .iter()
        .any(|r| r == "compact_backstop"));
    assert!(verified_backstop
        .reason_codes
        .iter()
        .any(|r| r == "backstop_fallback"));

    // 2. At backstop (175K) with snapshot unavailable/failed:
    // Compact anyway and raise explicit alert so thread is never stuck.
    let mut failed_snap = warm();
    failed_snap.current_tokens = 175_000;
    failed_snap.bookmark_unavailable = true;
    let alert_backstop = decide(&failed_snap, true, 0);
    assert_eq!(alert_backstop.decision, Compact);
    assert!(!alert_backstop.require_bookmark_verified);
    assert!(alert_backstop
        .reason_codes
        .iter()
        .any(|r| r == "snapshot_failed_backstop_alert"));

    // 3. Between backstop (175K) and hard ceiling (184K on 200K Claude) with mid_tool_chain
    // or live_subagent_wait: Defer with wait_for_idle, NO blocked_at_ceiling.
    // At/above hard ceiling (184K): Defer with wait_for_idle AND blocked_at_ceiling.
    for live_guard in ["mid_tool_chain", "live_subagent_wait"] {
        let mut raw = serde_json::json!(warm());
        raw["current_tokens"] = serde_json::json!(175_000);
        raw[live_guard] = serde_json::json!(true);
        let obs: Observation = serde_json::from_value(raw.clone()).unwrap();
        let res = decide(&obs, true, 0);
        assert_eq!(res.decision, Defer, "{live_guard} at backstop");
        assert!(res.reason_codes.iter().any(|r| r == "wait_for_idle"));
        assert!(!res.reason_codes.iter().any(|r| r == "blocked_at_ceiling"));

        raw["current_tokens"] = serde_json::json!(184_000);
        let at_ceil: Observation = serde_json::from_value(raw).unwrap();
        let ceil_res = decide(&at_ceil, true, 0);
        assert_eq!(ceil_res.decision, Defer, "{live_guard} at hard ceiling");
        assert!(ceil_res.reason_codes.iter().any(|r| r == "wait_for_idle"));
        assert!(ceil_res.reason_codes.iter().any(|r| r == "blocked_at_ceiling"));
    }

    // 3b. On a 1M Claude window, mid_tool_chain at 175K backstop defers cleanly without 409;
    // hard ceiling (1M - 16K = 984K) blocks.
    let mut one_m = warm();
    one_m.context_window = 1_000_000;
    one_m.current_tokens = 175_000;
    one_m.mid_tool_chain = true;
    let one_m_backstop = decide(&one_m, true, 0);
    assert_eq!(one_m_backstop.decision, Defer);
    assert!(!one_m_backstop.reason_codes.iter().any(|r| r == "blocked_at_ceiling"));
    one_m.current_tokens = 984_000;
    let one_m_ceiling = decide(&one_m, true, 0);
    assert_eq!(one_m_ceiling.decision, Defer);
    assert!(one_m_ceiling.reason_codes.iter().any(|r| r == "blocked_at_ceiling"));

    // 3c. Over-window disarmed thread still holds hysteresis and emits blocked_at_ceiling.
    let mut over_win = warm();
    over_win.current_tokens = 200_001;
    over_win.active_uncommitted_edit = true;
    let over_res = decide(&over_win, false, 1);
    assert_eq!(over_res.decision, Defer);
    assert!(over_res.reason_codes.iter().any(|r| r == "hysteresis_hold"));
    assert!(over_res.reason_codes.iter().any(|r| r == "blocked_at_ceiling"));

    // 4. At backstop with no blockers: ClearBookmarkRestore still beats Compact.
    let mut clean = warm();
    clean.current_tokens = 175_000;
    let res = decide(&clean, true, 0);
    assert_eq!(res.decision, ClearBookmarkRestore);
    assert!(res.require_bookmark_verified);
}

#[test]
fn new_model_price_profiles_and_claude_1h_ttl_default() {
    // Claude Opus 5.6: 0.05x read; 2.0x 1h write (and default when cache_ttl_seconds is None), 1.25x 5m write.
    let mut opus = Observation::new(
        "claude".into(),
        "claude-opus-5-6".into(),
        200_000,
        120_000,
    );
    opus.cache_state = "warm".into();
    opus.bookmark_unavailable = false;
    let opus_default = decide(&opus, true, 0);
    assert_eq!(opus_default.cost_comparison.cache_impact.read_multiplier, 0.05);
    assert_eq!(opus_default.cost_comparison.cache_impact.write_multiplier, 2.0);

    opus.cache_ttl_seconds = Some(3600);
    let opus_1h = decide(&opus, true, 0);
    assert_eq!(opus_1h.cost_comparison.cache_impact.write_multiplier, 2.0);

    opus.cache_ttl_seconds = Some(300);
    let opus_5m = decide(&opus, true, 0);
    assert_eq!(opus_5m.cost_comparison.cache_impact.write_multiplier, 1.25);

    // Codex gpt-6.2-sol and gpt-6-luna: 0.05x read; 1.25x 30m (default/1800s), 2.5x 12h (43200s).
    for codex_model in ["gpt-6.2-sol", "gpt-6-luna"] {
        let mut x = Observation::new("codex".into(), codex_model.into(), 400_000, 100_000);
        x.cache_state = "warm".into();
        x.bookmark_unavailable = false;
        let r_def = decide(&x, true, 0);
        assert_eq!(
            (r_def.ideal_trigger_tokens, r_def.hard_clear_tokens),
            (160_000, 100_000),
            "{codex_model}"
        );
        assert_eq!(r_def.cost_comparison.cache_impact.read_multiplier, 0.05);
        assert_eq!(r_def.cost_comparison.cache_impact.write_multiplier, 1.25);

        x.cache_ttl_seconds = Some(1800);
        let r_30m = decide(&x, true, 0);
        assert_eq!(r_30m.cost_comparison.cache_impact.write_multiplier, 1.25);

        x.cache_ttl_seconds = Some(43200);
        let r_12h = decide(&x, true, 0);
        assert_eq!(r_12h.cost_comparison.cache_impact.write_multiplier, 2.5);
    }
}

#[test]
fn idle_trigger_keeps_the_same_safety_checks() {
    let mut x = warm();
    x.current_tokens = 1000;
    let p = ContextPolicy {
        auto_clear_trigger: AutoClearTrigger::AfterIdleMinutes(30),
        ..Default::default()
    };
    let idle = |x: &Observation| {
        evaluate_at_idle(x, &p, &ThreadRuntime::default(), Some(30))
            .unwrap()
            .decision
    };
    assert_eq!(idle(&x), ClearBookmarkRestore);
    x.live_subagent_wait = true;
    assert_eq!(idle(&x), Defer);
}

#[test]
fn token_overrides_and_opt_outs_are_enforced() {
    let mut x = warm();
    let p = ContextPolicy {
        auto_clear_threshold_tokens: Some(120_000),
        auto_compact_threshold_tokens: Some(175_000),
        auto_restore_enabled: false,
        ..Default::default()
    };
    // Below backstop (150K) with clear disabled -> Defer, NEVER Compact!
    x.current_tokens = 150_000;
    let below = evaluate(&x, &p, &ThreadRuntime::default()).unwrap();
    assert_eq!(below.decision, Defer);
    assert_eq!(
        (
            below.ideal_trigger_tokens,
            below.hard_clear_tokens,
            below.rearm_tokens
        ),
        (175_000, 120_000, 105_000)
    );
    // At backstop (175K) with clear disabled -> Compact with verified snapshot required.
    x.current_tokens = 175_000;
    let at_backstop = evaluate(&x, &p, &ThreadRuntime::default()).unwrap();
    assert_eq!(at_backstop.decision, Compact);
    assert!(at_backstop.require_bookmark_verified);

    x.provider = "codex".into();
    assert!(evaluate(&x, &p, &ThreadRuntime::default()).is_err());
}

#[test]
fn explicit_rearm_is_monotone_and_handoff_clears_below_threshold() {
    let mut x = warm();
    for pct in [59, 60, 61] {
        let p = ContextPolicy {
            compact_rearm_pct: Some(pct),
            ..Default::default()
        };
        let r = evaluate(&x, &p, &ThreadRuntime::default()).unwrap();
        assert_eq!(r.rearm_tokens, 1750 * u64::from(pct));
    }
    x.task_handoff_complete = true;
    x.current_tokens = 500;
    let handoff = decide(&x, false, 0);
    assert_eq!(handoff.decision, ClearBookmarkRestore);
    assert!(handoff.require_bookmark_verified);
}

#[test]
fn saved_policies_cap_against_real_model_window_without_failing() {
    let x = warm(); // 200K claude-opus-5-6 (reserve 16K -> ceiling 184K)

    // 1. Legacy 80% compact / 95% clear after migration -> evaluates cleanly on 200K.
    let legacy_80_95: ContextPolicy = serde_json::from_value(serde_json::json!({
        "schema_version": 2,
        "auto_compact_enabled": true,
        "auto_compact_threshold_pct": 80,
        "auto_clear_enabled": true,
        "auto_clear_trigger": "after_task_handoff",
        "auto_clear_threshold_pct": 95,
        "compact_rearm_pct": 60,
        "context_window_k_tokens": null
    }))
    .unwrap();
    let (migrated_80_95, _) = legacy_80_95.migrate_legacy();
    let r1 = evaluate(&x, &migrated_80_95, &ThreadRuntime::default()).unwrap();
    assert!(r1.hard_clear_tokens + MIN_CLEAR_COMPACT_HEADROOM_TOKENS <= r1.ideal_trigger_tokens);
    assert!(r1.ideal_trigger_tokens < x.context_window);

    // 2. Legacy clear-only 190K on 200K window (compact = 170K pct): caps clear to 130K.
    let clear_only_190k = ContextPolicy {
        auto_clear_threshold_tokens: Some(190_000),
        auto_compact_threshold_tokens: None,
        ..Default::default()
    };
    let r2 = evaluate(&x, &clear_only_190k, &ThreadRuntime::default()).unwrap();
    assert_eq!(r2.ideal_trigger_tokens, 170_000);
    assert_eq!(r2.hard_clear_tokens, 130_000);

    // 3. PUT-accepted 80% clear / 85% compact on 200K window: caps clear to 130K.
    let put_80_85 = ContextPolicy {
        auto_clear_threshold_pct: Some(80),
        auto_compact_threshold_pct: 85,
        ..Default::default()
    };
    let r3 = evaluate(&x, &put_80_85, &ThreadRuntime::default()).unwrap();
    assert_eq!(r3.ideal_trigger_tokens, 170_000);
    assert_eq!(r3.hard_clear_tokens, 130_000);

    // 4. Global 200K clear / 300K compact evaluated on 200K model: caps compact below window
    // (ceiling 184K) and clear at or below backstop - 40K (144K).
    let global_200k_300k = ContextPolicy {
        auto_clear_threshold_tokens: Some(200_000),
        auto_compact_threshold_tokens: Some(300_000),
        ..Default::default()
    };
    let r4 = evaluate(&x, &global_200k_300k, &ThreadRuntime::default()).unwrap();
    assert!(r4.ideal_trigger_tokens < x.context_window);
    assert!(r4.hard_clear_tokens + MIN_CLEAR_COMPACT_HEADROOM_TOKENS <= r4.ideal_trigger_tokens);
    // The rearm mark follows the capped backstop, not the saved 300K.
    assert_eq!(r4.rearm_tokens, r4.ideal_trigger_tokens * 60 / 100);

    // An explicit limit inside the window still leaves the model's reserve (184K ceiling).
    let inside_reserve = ContextPolicy {
        auto_clear_threshold_tokens: Some(150_000),
        auto_compact_threshold_tokens: Some(195_000),
        ..Default::default()
    };
    let capped = evaluate(&x, &inside_reserve, &ThreadRuntime::default()).unwrap();
    assert_eq!(capped.ideal_trigger_tokens, 184_000);
    assert_eq!(capped.hard_clear_tokens, 144_000);
    assert_eq!(capped.rearm_tokens, 184_000 * 60 / 100);

    // 5. Small window where 40K headroom cannot fit: a blocked clear still compacts.
    let mut small = warm();
    small.context_window = 64_000;
    small.avg_turn_growth_tokens = 12_000; // ceiling = 64K - 16K - 12K = 36K (< 44K)
    small.current_tokens = 40_000;
    small.active_uncommitted_edit = true;
    let r5 = evaluate(&small, &put_80_85, &ThreadRuntime::default()).unwrap();
    assert_eq!(r5.decision, Compact);
    assert!(r5.reason_codes.iter().any(|r| r == "backstop_fallback"));
}

#[test]
fn small_windows_clear_first_and_keep_compaction_for_blocked_clears() {
    let half = ContextPolicy {
        auto_compact_threshold_pct: 50,
        auto_clear_threshold_pct: Some(45),
        compact_rearm_pct: Some(40),
        ..Default::default()
    };
    // A 70% clear lands after the explicit 40K compact limit.
    let mixed = ContextPolicy {
        auto_compact_threshold_tokens: Some(40_000),
        auto_clear_threshold_pct: Some(70),
        ..Default::default()
    };
    // A clear token limit lands after the 50% compact backstop.
    let late_tokens = ContextPolicy {
        auto_clear_threshold_tokens: Some(50_000),
        ..half.clone()
    };
    for policy in [half, mixed, late_tokens] {
        let run = |used: u64, blocked: bool| {
            let mut x = warm();
            x.context_window = 64_000;
            x.current_tokens = used;
            x.active_uncommitted_edit = blocked;
            evaluate(&x, &policy, &ThreadRuntime::default()).unwrap()
        };
        let probe = run(8_000, false);
        let (clear, backstop) = (probe.hard_clear_tokens, probe.ideal_trigger_tokens);
        assert!(clear <= backstop && backstop < 44_000, "{probe:?}");
        assert_eq!(run(clear - 1, false).decision, Defer);
        assert_eq!(run(clear, false).decision, ClearBookmarkRestore);
        assert_eq!(run(backstop, false).decision, ClearBookmarkRestore);
        // `backstop`, then past the hard ceiling.
        for used in [backstop, 60_000, 63_999] {
            let blocked = run(used, true);
            assert_eq!(blocked.decision, Compact, "{used}: {blocked:?}");
            assert!(blocked.reason_codes.iter().any(|r| r == "backstop_fallback"));
        }
        if clear < backstop {
            assert_eq!(run(backstop - 1, true).decision, Defer);
        }
    }
}
