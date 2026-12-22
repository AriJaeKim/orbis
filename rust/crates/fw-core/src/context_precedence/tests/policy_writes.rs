//! Policy write validation and provider native limits.
use super::*;

#[test]
fn validate_orbis_policy_write_enforces_40k_headroom() {
    let invalid = json!({
        "auto_clear_threshold_tokens": 150_000,
        "auto_compact_threshold_tokens": 155_000,
        "auto_clear_threshold_pct": 60,
        "auto_compact_threshold_pct": 85
    });
    let report = validate_orbis_policy_write(&invalid, None, fixed_now());
    assert_eq!(report.state, PrecedenceState::Blocked);
    assert!(report.blocking_message().is_some());

    let valid = json!({
        "auto_clear_threshold_tokens": 120_000,
        "auto_compact_threshold_tokens": 175_000,
        "auto_clear_threshold_pct": 60,
        "auto_compact_threshold_pct": 85
    });
    let ok = validate_orbis_policy_write(&valid, None, fixed_now());
    assert_eq!(ok.state, PrecedenceState::Ok);
    assert!(ok.blocking_message().is_none());
}

#[test]
fn claude_1m_window_and_pct_override_combine_correctly() {
    // 1. Top-level model [1m] + CLAUDE_AUTOCOMPACT_PCT_OVERRIDE=20 -> 200K compact (>= 120K+40K).
    let fx = TempFixture::new("claude-1m-top");
    fx.write(
        "home/.claude/workflow.json",
        &json!({ "clear_threshold_tokens": 120_000 }).to_string(),
    );
    fx.write(
        "home/.claude/settings.json",
        &json!({
            "model": "claude-opus-5-6[1m]",
            "env": { "CLAUDE_AUTOCOMPACT_PCT_OVERRIDE": "20" }
        })
        .to_string(),
    );
    let ok = evaluate_from_paths(&fx.paths(), fixed_now());
    assert_eq!(ok.state, PrecedenceState::Ok, "{ok:?}");

    // 2. Both CLAUDE_CODE_AUTO_COMPACT_WINDOW (175K) and CLAUDE_AUTOCOMPACT_PCT_OVERRIDE (80)
    // combine to 140K, violating 120K + 40K = 160K!
    let fx2 = TempFixture::new("claude-win-and-pct");
    fx2.write(
        "home/.claude/workflow.json",
        &json!({ "clear_threshold_tokens": 120_000 }).to_string(),
    );
    fx2.write(
        "home/.claude/settings.json",
        &json!({
            "env": {
                "ANTHROPIC_MODEL": "claude-opus-5-6[1m]",
                "CLAUDE_CODE_AUTO_COMPACT_WINDOW": "175000",
                "CLAUDE_AUTOCOMPACT_PCT_OVERRIDE": "80"
            }
        })
        .to_string(),
    );
    let blocked = evaluate_from_paths(&fx2.paths(), fixed_now());
    assert_eq!(blocked.state, PrecedenceState::Blocked, "{blocked:?}");
    assert_eq!(blocked.reason, "clear_compact_headroom_violated");
}

#[test]
fn settings_unreadable_does_not_mask_unregistered_handoff_and_zero_metric_is_valid() {
    let fx = TempFixture::new("unreadable-no-mask");
    fx.write(
        "home/.claude/workflow.json",
        &json!({
            "clear_threshold_tokens": 120_000,
            "handoff_snapshot": { "enabled": true }
        })
        .to_string(),
    );
    fx.write(
        "home/.claude/settings.json",
        &json!({ "env": { "CLAUDE_CODE_AUTO_COMPACT_WINDOW": "bad" } }).to_string(),
    );
    let report = evaluate_from_paths(&fx.paths(), fixed_now());
    assert_eq!(report.state, PrecedenceState::Blocked, "{report:?}");
    assert_eq!(report.reason, "handoff_snapshot_not_registered");

    // metric_path reading 0 tokens is valid; thread_token_limits checked against native_compact_limit.
    let fx2 = TempFixture::new("agy-zero-and-thread-limits");
    let metric = fx2.root.join("skill/metric.json");
    fx2.write("skill/metric.json", &json!({ "context_tokens": 0 }).to_string());
    fx2.write(
        "skill/hooks-config.json",
        &json!({
            "enabled": true,
            "modules": {
                "auto_clear": {
                    "enabled": true,
                    "token_limit": 120_000,
                    "compact_mode": "off",
                    "native_compact_limit": 175_000,
                    "metric_path": metric.to_string_lossy(),
                    "thread_token_limits": { "t1": 150_000 }
                }
            }
        })
        .to_string(),
    );
    let r2 = evaluate_from_paths(&fx2.paths(), fixed_now());
    assert_eq!(r2.state, PrecedenceState::Blocked, "{r2:?}");
    assert_eq!(r2.reason, "clear_compact_headroom_violated");
    assert!(!r2.findings.iter().any(|f| f.reason == "token_count_unreadable"));
}

#[test]
fn validate_orbis_policy_write_ignores_unrelated_provider_issues_but_blocks_direct_conflicts() {
    let fx = TempFixture::new("write-scope");
    // Unrelated broken antigravity hook registration + unreadable claude settings.
    fx.write(
        "skill/hooks-config.json",
        &json!({
            "enabled": true,
            "modules": { "handoff_snapshot": { "enabled": true } }
        })
        .to_string(),
    );
    fx.write(
        "home/.codex/config.toml",
        "model_auto_compact_token_limit = 160000\n",
    );
    let valid_orbis = json!({
        "auto_clear_threshold_tokens": 110_000,
        "auto_compact_threshold_tokens": 160_000,
        "auto_clear_threshold_pct": 60,
        "auto_compact_threshold_pct": 85
    });
    let ok = validate_orbis_policy_write(&valid_orbis, Some(&fx.paths()), fixed_now());
    assert_eq!(ok.state, PrecedenceState::Ok, "{ok:?}");
    assert!(ok.blocking_message().is_none());

    // Direct conflict: candidate Orbis clear 130K vs Codex native compact 160K (< 40K headroom).
    let conflicting = json!({
        "auto_clear_threshold_tokens": 130_000,
        "auto_compact_threshold_tokens": 175_000,
        "auto_clear_threshold_pct": 60,
        "auto_compact_threshold_pct": 85
    });
    let blocked = validate_orbis_policy_write(&conflicting, Some(&fx.paths()), fixed_now());
    assert_eq!(blocked.state, PrecedenceState::Blocked, "{blocked:?}");
    assert!(blocked.blocking_message().is_some());
}

#[test]
fn later_bookmark_does_not_invalidate_persisted_compaction_snapshot_receipt() {
    let now = fixed_now();
    let fx = TempFixture::new("later-bm");
    let compact_at = now - Duration::minutes(20);
    let later_bookmark = now - Duration::minutes(1);
    fx.write(
        "skill/daemon/sessions/profiles/orbis-ok.json",
        &json!({
            "schema_version": 1,
            "revision": 4,
            "thread_key": "orbis:thr-ok",
            "updated_at": later_bookmark.to_rfc3339(),
            "overrides": {},
            "bindings": {},
            "runtime": {
                "hysteresis_armed": false,
                "prior_compactions": 1,
                "last_compact": compact_at.to_rfc3339(),
                "last_compact_snapshot": compact_at.to_rfc3339(),
                "last_compact_snapshot_sha": "snap-sha-1",
                "last_bookmark": later_bookmark.to_rfc3339(),
                "last_bookmark_sha": "later-sha-2",
                "observed_tokens": 80_000,
                "token_source": "reported"
            }
        })
        .to_string(),
    );
    let report = evaluate_from_paths(&fx.paths(), now);
    assert_eq!(report.state, PrecedenceState::Ok, "{report:?}");
}

#[test]
fn codex_config_without_native_limit_and_unparseable_clear_emit_unknown() {
    let fx = TempFixture::new("codex-unknown");
    fx.write("home/.codex/config.toml", "model = \"gpt-6.3-astra\"\n");
    let report = evaluate_from_paths(&fx.paths(), fixed_now());
    assert_eq!(report.state, PrecedenceState::Unknown, "{report:?}");
    assert_eq!(report.reason, "codex_native_limit_unknown");

    let fx2 = TempFixture::new("codex-bad-clear");
    fx2.write(
        "home/.codex/config.toml",
        "model_auto_compact_token_limit = 160000\nauto_clear_threshold_tokens = \"bad\"\n",
    );
    let r2 = evaluate_from_paths(&fx2.paths(), fixed_now());
    assert_eq!(r2.state, PrecedenceState::Unknown, "{r2:?}");
    assert_eq!(r2.reason, "codex_clear_limit_unreadable");
}

#[test]
fn orbis_write_uses_claude_workflow_window_and_ignores_unrelated_broken_windows() {
    let candidate = json!({
        "schema_version": 3,
        "auto_clear_threshold_tokens": 120_000,
        "auto_compact_threshold_tokens": 175_000,
        "auto_clear_threshold_pct": 60,
        "auto_compact_threshold_pct": 85
    });

    // A 1M workflow window makes a 250K native limit valid.
    let fx = TempFixture::new("claude-1m-workflow");
    fx.write("skill/workflow.json", &json!({"model_window_tokens": 1_000_000}).to_string());
    fx.write(
        "home/.claude/settings.json",
        &json!({"env": {"CLAUDE_CODE_AUTO_COMPACT_WINDOW": "250000"}}).to_string(),
    );
    let report = validate_orbis_policy_write(&candidate, Some(&fx.paths()), fixed_now());
    assert_eq!(report.state, PrecedenceState::Ok, "{report:?}");

    // A percentage override resolves against that window: 20% of 1M is 200K, not 40K of 200K.
    fx.write(
        "home/.claude/settings.json",
        &json!({"env": {"CLAUDE_AUTOCOMPACT_PCT_OVERRIDE": "20"}}).to_string(),
    );
    let report = validate_orbis_policy_write(&candidate, Some(&fx.paths()), fixed_now());
    assert_eq!(report.state, PrecedenceState::Ok, "{report:?}");

    // Claude's own 200K-on-200K defect is Claude's finding, not a reason to reject the write.
    let broken = TempFixture::new("claude-200k-on-200k");
    broken.write(
        "home/.claude/settings.json",
        &json!({"env": {"CLAUDE_CODE_AUTO_COMPACT_WINDOW": "200000"}}).to_string(),
    );
    let report = validate_orbis_policy_write(&candidate, Some(&broken.paths()), fixed_now());
    assert_eq!(report.state, PrecedenceState::Ok, "{report:?}");
    let doctor = evaluate_from_paths(&broken.paths(), fixed_now());
    assert!(doctor.findings.iter().any(|f| f.provider == "claude"
        && f.state == PrecedenceState::Blocked
        && f.reason == "compact_backstop_ge_window"), "{doctor:?}");
}

#[test]
fn modelless_override_is_checked_against_every_provider() {
    let fx = TempFixture::new("modelless-override");
    fx.write(
        "home/.codex/config.toml",
        "model_auto_compact_token_limit = 160000\nmodel_context_window = 272000\n",
    );
    let check = |selector: &str, value: &str| {
        let mut candidate = json!({
            "schema_version": 3,
            "auto_clear_threshold_tokens": 100_000,
            "auto_compact_threshold_tokens": 160_000,
            "threshold_overrides": [{
                "auto_clear_threshold_tokens": 150_000,
                "auto_compact_threshold_tokens": 195_000
            }]
        });
        candidate["threshold_overrides"][0][selector] = json!(value);
        validate_orbis_policy_write(&candidate, Some(&fx.paths()), fixed_now())
    };
    for (selector, value) in [("task", "deep_research"), ("effort", "high")] {
        let report = check(selector, value);
        assert_eq!(report.state, PrecedenceState::Blocked, "{selector}: {report:?}");
        assert_eq!(report.reason, "clear_compact_headroom_violated");
    }
    // The same limits scoped to a Claude model never meet Codex compaction.
    assert_eq!(check("model", "claude-opus-5-6").state, PrecedenceState::Ok);
}
