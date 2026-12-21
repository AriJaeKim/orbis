use super::*;

fn warm() -> Observation {
    let mut x = Observation::new(
        "claudeAgent".into(),
        "claude-opus-5-5".into(),
        200000,
        170000,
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
    let mut x = Observation::new("gemini".into(), "gemini-4-neon".into(), 400000, 390000);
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
fn reference_example_and_hysteresis() {
    let mut x = warm();
    let result = decide(&x, true, 0);
    assert_eq!(result.decision, Compact);
    assert!(!result.next_armed && !result.require_bookmark_verified);
    assert_eq!(
        (
            result.ideal_trigger_tokens,
            result.hard_clear_tokens,
            result.rearm_tokens
        ),
        (155000, 180000, 93000)
    );
    let cost = result.cost_comparison;
    assert_eq!(
        (
            cost.compact_effective_tokens,
            cost.clear_restore_effective_tokens,
            cost.estimated_savings_tokens
        ),
        (48200, 99500, 51300)
    );
    assert_eq!(cost.estimated_savings_pct, 51.56);
    assert_eq!(cost.cache_impact.cold_rebuild_tokens, 10000);
    assert_eq!(decide(&x, false, 1).reason_codes, ["hysteresis_hold"]);
    x.current_tokens = 93001;
    assert!(!decide(&x, false, 1).next_armed);
    x.current_tokens -= 1;
    let below = decide(&x, false, 1);
    assert!(below.next_armed && !below.trigger_hit);
    assert_eq!(below.reason_codes, ["below_trigger", "rearmed"]);
}

#[test]
fn force_and_price_decisions_require_verified_bookmarks() {
    let mut x = warm();
    x.task_handoff_complete = true;
    let cheap = decide(&x, true, 0);
    assert_eq!(cheap.reason_codes, ["task_handoff"]);
    x.tool_output_bloat_ratio = 0.60;
    let bloated = decide(&x, false, 0);
    assert_eq!(bloated.reason_codes, ["task_handoff", "bloated_handoff"]);
    x = warm();
    let fatigue = decide(&x, false, 2);
    assert_eq!(fatigue.reason_codes, ["compaction_limit"]);
    x.current_tokens = 180000;
    let hard = decide(&x, false, 1);
    assert_eq!(hard.reason_codes, ["hard_ceiling"]);
    for r in [cheap, bloated, fatigue, hard] {
        assert_eq!(r.decision, ClearBookmarkRestore);
        assert!(r.require_bookmark_verified && r.next_armed);
    }
}

#[test]
fn safety_and_size_guards_never_allow_emergency_clear() {
    for flag in [
        "mid_tool_chain",
        "live_subagent_wait",
        "active_uncommitted_edit",
        "bookmark_unavailable",
        "restore_too_large",
    ] {
        let mut raw = serde_json::json!(warm());
        raw["current_tokens"] = serde_json::json!(180000);
        if flag == "restore_too_large" {
            raw["bookmark_tokens"] = serde_json::json!(172000);
        } else {
            raw[flag] = serde_json::json!(true);
        }
        let x: Observation = serde_json::from_value(raw).unwrap();
        let blocked = decide(&x, false, 2);
        assert_eq!(blocked.decision, Defer);
        assert!(blocked.reason_codes.contains(&flag.to_string()));
        assert_eq!(blocked.reason_codes.last().unwrap(), "blocked_at_ceiling");
        assert_eq!(
            decide(&x, true, 2).decision,
            if x.mid_tool_chain || x.live_subagent_wait {
                Defer
            } else {
                Compact
            }
        );
    }
    let mut x = warm();
    x.prefix_tokens = 179000;
    assert_eq!(decide(&x, true, 0).decision, Defer);
    x.current_tokens = x.context_window + 1;
    assert!(
        decide(&x, true, 0)
            .reason_codes
            .contains(&"blocked_at_ceiling".into())
    );
    x.prefix_tokens = 0;
    assert_eq!(decide(&x, false, 0).decision, ClearBookmarkRestore);
}

#[test]
fn reference_model_vectors_include_price_breaks_and_prefix_penalties() {
    for (provider, id, ideal, hard, compact, clear) in [
        ("claude", "claude-opus-5-6", 155000, 379000, 103885, 143900),
        (
            "anthropic",
            "claude-sonnet-5-6",
            155000,
            379000,
            103885,
            143900,
        ),
        ("claude", "claude-opus-5-5", 155000, 379000, 103885, 143900),
        (
            "anthropic",
            "claude-sonnet-5-5",
            155000,
            379000,
            103885,
            143900,
        ),
        ("claude", "claude-fable-5-2", 155000, 379000, 92198, 142525),
        ("claude", "claude-haiku-5-5", 155000, 380000, 279660, 146650),
        ("openai", "gpt-6.3-astra", 262000, 363000, 122935, 143900),
        ("codex", "gpt-6.2-astra", 262000, 363000, 122935, 143900),
        ("codex", "gpt-6.1-terra", 262000, 363000, 122935, 143900),
        (
            "antigravity",
            "gemini-4-neon",
            250000,
            371000,
            94560,
            141150,
        ),
        ("gemini", "gemini-4-carbon", 250000, 371000, 94560, 141150),
        ("gemini", "gemini-4-hydrogen", 250000, 371000, 94560, 141150),
    ] {
        let x = Observation {
            provider: provider.into(),
            model: id.into(),
            context_window: 400000,
            current_tokens: 281000,
            task_profile: "long_session".into(),
            avg_turn_growth_tokens: 5000,
            stale_turn_ratio: 0.1,
            tool_output_bloat_ratio: 0.2,
            compact_mutates_prefix: true,
            ..warm()
        };
        let r = decide(&x, true, 0);
        assert_eq!(
            (r.ideal_trigger_tokens, r.hard_clear_tokens, r.rearm_tokens),
            (
                ideal,
                hard,
                if provider == "codex" || provider == "openai" {
                    240000
                } else {
                    ideal * 60 / 100
                }
            ),
            "{id}"
        );
        assert_eq!(
            (
                r.cost_comparison.compact_effective_tokens,
                r.cost_comparison.clear_restore_effective_tokens
            ),
            (compact, clear),
            "{id}"
        );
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
        auto_compact_threshold_tokens: Some(150000),
        auto_clear_threshold_tokens: Some(175000),
        auto_restore_enabled: false,
        ..Default::default()
    };
    x.current_tokens = 175000;
    let r = evaluate(&x, &p, &ThreadRuntime::default()).unwrap();
    assert_eq!(
        (r.ideal_trigger_tokens, r.hard_clear_tokens, r.rearm_tokens),
        (150000, 175000, 90000)
    );
    assert_eq!(r.decision, Compact);
    x.provider = "codex".into();
    assert!(evaluate(&x, &p, &ThreadRuntime::default()).is_err());
}

#[test]
fn explicit_rearm_is_monotone_and_handoff_beats_price() {
    let mut x = warm();
    for pct in [59, 60, 61] {
        let p = ContextPolicy {
            compact_rearm_pct: Some(pct),
            ..Default::default()
        };
        let r = evaluate(&x, &p, &ThreadRuntime::default()).unwrap();
        assert_eq!(r.rearm_tokens, 1550 * u64::from(pct));
    }
    x.cache_state = "cold".into();
    let r = decide(&x, true, 0);
    assert!(
        r.cost_comparison.clear_restore_effective_tokens
            < r.cost_comparison.compact_effective_tokens
    );
    assert_eq!(r.decision, Compact);
    x.task_handoff_complete = true;
    x.current_tokens = 500;
    assert_eq!(decide(&x, false, 0).decision, ClearBookmarkRestore);
}
