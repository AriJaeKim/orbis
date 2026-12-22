use super::*;
use chrono::{Duration, TimeZone};
use serde_json::json;
use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempFixture {
    root: PathBuf,
}

impl TempFixture {
    fn new(label: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "fw-core-ctx-prec-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("skill/daemon/sessions/profiles")).unwrap();
        fs::create_dir_all(root.join("skill/daemon/sessions/delegates")).unwrap();
        fs::create_dir_all(root.join("home/.claude")).unwrap();
        fs::create_dir_all(root.join("home/.codex")).unwrap();
        Self { root }
    }

    fn paths(&self) -> ContextPrecedencePaths {
        ContextPrecedencePaths::discover(
            Some(&self.root.join("skill")),
            Some(&self.root.join("skill/daemon")),
            Some(&self.root.join("home")),
            true,
        )
    }

    fn write(&self, rel: &str, content: &str) {
        let path = self.root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }
}

impl Drop for TempFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn fixed_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 22, 12, 0, 0).unwrap()
}

#[test]
fn legacy_antigravity_180k_clear_150k_t3_compact_is_blocked() {
    let fx = TempFixture::new("legacy-agy");
    fx.write(
        "skill/hooks-config.json",
        &json!({
            "enabled": true,
            "modules": {
                "auto_clear": {
                    "enabled": true,
                    "token_limit": 180_000,
                    "compact_mode": "t3_compact",
                    "compact_token_limit": 150_000,
                    "compact_schedule": null
                }
            }
        })
        .to_string(),
    );
    let report = evaluate_from_paths(&fx.paths(), fixed_now());
    assert_eq!(report.state, PrecedenceState::Blocked);
    assert!(report
        .findings
        .iter()
        .any(|f| f.provider == "antigravity" && f.reason == "clear_compact_headroom_violated"));
    assert!(report
        .findings
        .iter()
        .any(|f| f.provider == "antigravity" && f.reason == "clear_cannot_fire_t3_compact_no_schedule"));
}

#[test]
fn legacy_claude_150k_clear_155k_compact_is_blocked() {
    let fx = TempFixture::new("legacy-claude");
    fx.write(
        "home/.claude/workflow.json",
        &json!({ "clear_threshold_tokens": 150_000 }).to_string(),
    );
    fx.write(
        "home/.claude/settings.json",
        &json!({
            "env": { "CLAUDE_CODE_AUTO_COMPACT_WINDOW": "155000" }
        })
        .to_string(),
    );
    let report = evaluate_from_paths(&fx.paths(), fixed_now());
    assert_eq!(report.state, PrecedenceState::Blocked);
    assert_eq!(report.reason, "clear_compact_headroom_violated");
}

#[test]
fn proposed_claude_120k_175k_and_codex_100k_160k_pass_40k_rule() {
    let fx = TempFixture::new("proposed-ok");
    fx.write(
        "home/.claude/workflow.json",
        &json!({
            "claude": { "clear_threshold_tokens": 120_000 },
            "codex": { "clear_threshold_tokens": 100_000 }
        })
        .to_string(),
    );
    fx.write(
        "home/.claude/settings.json",
        &json!({
            "env": { "CLAUDE_CODE_AUTO_COMPACT_WINDOW": "175000" }
        })
        .to_string(),
    );
    fx.write(
        "home/.codex/config.toml",
        "model_auto_compact_token_limit = 160000\nmodel_context_window = 272000\n",
    );
    let report = evaluate_from_paths(&fx.paths(), fixed_now());
    assert_eq!(report.state, PrecedenceState::Ok, "{report:?}");
    assert_eq!(report.reason, "context_precedence_ok");
    assert!(report.checked_providers.contains(&"claude".to_owned()));
    assert!(report.checked_providers.contains(&"codex".to_owned()));
}

#[test]
fn antigravity_with_unknown_native_limit_returns_unknown_not_ok() {
    let fx = TempFixture::new("agy-unknown");
    fx.write(
        "skill/hooks-config.json",
        &json!({
            "enabled": true,
            "modules": {
                "auto_clear": {
                    "enabled": true,
                    "trigger": "token_only",
                    "token_limit": 150_000,
                    "compact_mode": "off",
                    "compact_token_limit": 0
                }
            }
        })
        .to_string(),
    );
    let report = evaluate_from_paths(&fx.paths(), fixed_now());
    assert_eq!(report.state, PrecedenceState::Unknown);
    assert_ne!(report.state, PrecedenceState::Ok);
    assert_eq!(report.reason, "antigravity_native_limit_unknown");
}

#[test]
fn compact_backstop_ge_model_window_is_blocked() {
    let fx = TempFixture::new("backstop-ge-window");
    fx.write(
        "home/.claude/workflow.json",
        &json!({ "clear_threshold_tokens": 120_000, "model_window_tokens": 200_000 }).to_string(),
    );
    fx.write(
        "home/.claude/settings.json",
        &json!({
            "env": { "CLAUDE_CODE_AUTO_COMPACT_WINDOW": "200000" }
        })
        .to_string(),
    );
    let report = evaluate_from_paths(&fx.paths(), fixed_now());
    assert_eq!(report.state, PrecedenceState::Blocked);
    assert_eq!(report.reason, "compact_backstop_ge_window");
}

#[test]
fn handoff_snapshot_enabled_without_hook_registration_is_blocked() {
    let fx = TempFixture::new("handoff-unregistered");
    fx.write(
        "skill/hooks-config.json",
        &json!({
            "enabled": true,
            "modules": {
                "handoff_snapshot": { "enabled": true }
            }
        })
        .to_string(),
    );
    let blocked = evaluate_from_paths(&fx.paths(), fixed_now());
    assert_eq!(blocked.state, PrecedenceState::Blocked);
    assert_eq!(blocked.reason, "handoff_snapshot_not_registered");

    // Registering handoff_snapshot in hooks clears the block.
    fx.write(
        "home/.claude/settings.json",
        &json!({
            "hooks": {
                "Stop": [{ "type": "command", "command": "fw-hook-shim --module handoff_snapshot" }]
            }
        })
        .to_string(),
    );
    let ok = evaluate_from_paths(&fx.paths(), fixed_now());
    assert_eq!(ok.state, PrecedenceState::Ok, "{ok:?}");
}

#[test]
fn compaction_without_verified_snapshot_in_prior_10m_is_blocked() {
    let now = fixed_now();
    let fx = TempFixture::new("compact-no-snap");
    let compact_at = now - Duration::minutes(2);
    let stale_bookmark = compact_at - Duration::minutes(11);
    // 1. Pre-upgrade record lacking last_compact_snapshot* receipt fields -> Unknown (not Blocked).
    fx.write(
        "skill/daemon/sessions/profiles/orbis-a.json",
        &json!({
            "schema_version": 1,
            "revision": 2,
            "thread_key": "orbis:thr-a",
            "updated_at": compact_at.to_rfc3339(),
            "overrides": {},
            "bindings": {},
            "runtime": {
                "hysteresis_armed": false,
                "prior_compactions": 1,
                "last_compact": compact_at.to_rfc3339(),
                "last_bookmark": stale_bookmark.to_rfc3339(),
                "last_bookmark_sha": "abc123",
                "observed_tokens": 90_000,
                "token_source": "reported"
            }
        })
        .to_string(),
    );
    let legacy = evaluate_from_paths(&fx.paths(), now);
    assert_eq!(legacy.state, PrecedenceState::Unknown, "{legacy:?}");
    assert_eq!(legacy.reason, "legacy_compaction_snapshot_unknown");

    // 2. Post-upgrade record with stale last_compact_snapshot (>10 min) -> Blocked.
    fx.write(
        "skill/daemon/sessions/profiles/orbis-a.json",
        &json!({
            "schema_version": 1,
            "revision": 2,
            "thread_key": "orbis:thr-a",
            "updated_at": compact_at.to_rfc3339(),
            "overrides": {},
            "bindings": {},
            "runtime": {
                "hysteresis_armed": false,
                "prior_compactions": 1,
                "last_compact": compact_at.to_rfc3339(),
                "last_compact_snapshot": stale_bookmark.to_rfc3339(),
                "last_compact_snapshot_sha": "stale-sha",
                "observed_tokens": 90_000,
                "token_source": "reported"
            }
        })
        .to_string(),
    );
    let blocked = evaluate_from_paths(&fx.paths(), now);
    assert_eq!(blocked.state, PrecedenceState::Blocked);
    assert_eq!(blocked.reason, "compaction_without_verified_snapshot");

    // 3. Moving the verified bookmark within 10 minutes before compaction passes.
    let fresh_bookmark = compact_at - Duration::minutes(5);
    fx.write(
        "skill/daemon/sessions/profiles/orbis-a.json",
        &json!({
            "schema_version": 1,
            "revision": 3,
            "thread_key": "orbis:thr-a",
            "updated_at": compact_at.to_rfc3339(),
            "overrides": {},
            "bindings": {},
            "runtime": {
                "hysteresis_armed": false,
                "prior_compactions": 1,
                "last_compact": compact_at.to_rfc3339(),
                "last_bookmark": fresh_bookmark.to_rfc3339(),
                "last_bookmark_sha": "abc123",
                "observed_tokens": 90_000,
                "token_source": "reported"
            }
        })
        .to_string(),
    );
    let ok = evaluate_from_paths(&fx.paths(), now);
    assert_eq!(ok.state, PrecedenceState::Ok, "{ok:?}");
}

#[test]
fn overdue_clear_receipt_and_repeated_child_compactions_warn() {
    let now = fixed_now();
    let fx = TempFixture::new("warns");
    let old_obs = now - Duration::minutes(12);
    fx.write(
        "skill/daemon/sessions/profiles/orbis-over.json",
        &json!({
            "schema_version": 1,
            "revision": 1,
            "thread_key": "orbis:thr-over",
            "updated_at": old_obs.to_rfc3339(),
            "overrides": { "auto_clear_threshold_tokens": 120_000 },
            "bindings": {},
            "runtime": {
                "hysteresis_armed": true,
                "observed_tokens": 135_000,
                "token_source": "reported"
            }
        })
        .to_string(),
    );
    let warn1 = evaluate_from_paths(&fx.paths(), now);
    assert_eq!(warn1.state, PrecedenceState::Warn);
    assert_eq!(warn1.reason, "thread_over_clear_limit_no_receipt");

    let fx2 = TempFixture::new("child-compact");
    let compact_at = now - Duration::minutes(1);
    let bm_at = compact_at - Duration::minutes(1);
    fx2.write(
        "skill/daemon/sessions/profiles/orbis-child.json",
        &json!({
            "schema_version": 1,
            "revision": 3,
            "thread_key": "orbis:child-1",
            "updated_at": compact_at.to_rfc3339(),
            "overrides": {},
            "bindings": { "role": "delegate" },
            "runtime": {
                "hysteresis_armed": false,
                "prior_compactions": 2,
                "last_compact": compact_at.to_rfc3339(),
                "last_bookmark": bm_at.to_rfc3339(),
                "last_bookmark_sha": "deadbeef",
                "observed_tokens": 80_000,
                "token_source": "reported"
            }
        })
        .to_string(),
    );
    let warn2 = evaluate_from_paths(&fx2.paths(), now);
    assert_eq!(warn2.state, PrecedenceState::Warn);
    assert_eq!(warn2.reason, "delegated_child_compacted_repeatedly");
}

#[test]
fn unreadable_native_limit_returns_unknown_never_ok() {
    let fx = TempFixture::new("unreadable");
    fx.write(
        "home/.claude/settings.json",
        &json!({ "env": { "CLAUDE_CODE_AUTO_COMPACT_WINDOW": "not-a-number" } }).to_string(),
    );
    let report = evaluate_from_paths(&fx.paths(), fixed_now());
    assert_eq!(report.state, PrecedenceState::Unknown);
    assert_eq!(report.reason, "claude_native_limit_unreadable");
}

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
fn doctor_migrates_legacy_orbis_policy_and_thread_overrides_without_false_block() {
    let now = fixed_now();
    let fx = TempFixture::new("legacy-orbis-migrate");
    // Legacy v2 policy with 80% compact / 95% clear + inverted tokens.
    fx.write(
        "skill/daemon/sessions/context-policy.json",
        &json!({
            "schema_version": 1,
            "context_policy": {
                "schema_version": 2,
                "auto_compact_enabled": true,
                "auto_compact_threshold_pct": 80,
                "auto_clear_enabled": true,
                "auto_clear_trigger": "after_task_handoff",
                "auto_clear_threshold_pct": 95,
                "auto_compact_threshold_tokens": 120_000,
                "auto_clear_threshold_tokens": 175_000
            }
        })
        .to_string(),
    );
    // Legacy thread profile with pre-flip inverted token overrides.
    fx.write(
        "skill/daemon/sessions/profiles/orbis-legacy.json",
        &json!({
            "schema_version": 1,
            "revision": 2,
            "thread_key": "orbis:legacy",
            "updated_at": now.to_rfc3339(),
            "overrides": {
                "auto_compact_threshold_tokens": 110_000,
                "auto_clear_threshold_tokens": 165_000
            },
            "bindings": {},
            "runtime": {
                "hysteresis_armed": true,
                "observed_tokens": 50_000,
                "token_source": "reported"
            }
        })
        .to_string(),
    );
    let report = evaluate_from_paths(&fx.paths(), now);
    assert_eq!(report.state, PrecedenceState::Ok, "{report:?}");
    assert!(!report.findings.iter().any(|f| f.reason == "clear_compact_pct_inverted"));
    assert!(!report.findings.iter().any(|f| f.reason == "clear_compact_headroom_violated"));
}

#[test]
fn doctor_evaluate_from_paths_detects_orbis_vs_native_provider_conflict() {
    let now = fixed_now();
    let fx = TempFixture::new("doctor-cross-provider");
    fx.write(
        "skill/daemon/sessions/context-policy.json",
        &json!({
            "schema_version": 1,
            "context_policy": {
                "schema_version": 3,
                "auto_compact_enabled": true,
                "auto_compact_threshold_pct": 85,
                "auto_clear_enabled": true,
                "auto_clear_trigger": "after_task_handoff",
                "auto_clear_threshold_pct": 60,
                "auto_clear_threshold_tokens": 130_000,
                "auto_compact_threshold_tokens": 175_000
            }
        })
        .to_string(),
    );
    fx.write(
        "home/.codex/config.toml",
        "model_auto_compact_token_limit = 160000\nmodel_context_window = 272000\n",
    );
    let report = evaluate_from_paths(&fx.paths(), now);
    assert_eq!(report.state, PrecedenceState::Blocked, "{report:?}");
    assert!(report.findings.iter().any(|f| {
        f.provider == "orbis"
            && f.state == PrecedenceState::Blocked
            && f.reason == "clear_compact_headroom_violated"
    }));

    // Antigravity conflict from skill_dir hooks-config.json is checked even when host_home is None.
    let fx2 = TempFixture::new("doctor-agy-no-home");
    fx2.write(
        "skill/hooks-config.json",
        &json!({
            "enabled": true,
            "modules": {
                "auto_clear": {
                    "enabled": true,
                    "token_limit": 110_000,
                    "compact_mode": "t3_compact",
                    "compact_token_limit": 160_000,
                    "compact_schedule": { "interval_minutes": 30 }
                }
            }
        })
        .to_string(),
    );
    let paths_no_home = ContextPrecedencePaths::discover(
        Some(&fx2.root.join("skill")),
        Some(&fx2.root.join("skill/daemon")),
        None,
        true,
    );
    let candidate = json!({
        "schema_version": 3,
        "auto_clear_threshold_tokens": 130_000,
        "auto_compact_threshold_tokens": 175_000,
        "auto_clear_threshold_pct": 60,
        "auto_compact_threshold_pct": 85
    });
    let write_report = validate_orbis_policy_write(&candidate, Some(&paths_no_home), now);
    assert_eq!(write_report.state, PrecedenceState::Blocked, "{write_report:?}");
    assert_eq!(write_report.reason, "clear_compact_headroom_violated");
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

#[test]
fn doctor_reports_invalid_thread_override_under_v3_policy() {
    let now = fixed_now();
    let fx = TempFixture::new("v3-invalid-thread");
    fx.write(
        "skill/daemon/sessions/context-policy.json",
        &json!({"schema_version": 1, "context_policy": {
            "schema_version": 3,
            "auto_compact_threshold_pct": 85,
            "auto_clear_threshold_pct": 60,
            "auto_clear_threshold_tokens": 100_000,
            "auto_compact_threshold_tokens": 160_000
        }})
        .to_string(),
    );
    // Both an explicit pair and a lone clear that conflicts with the inherited 160K compact.
    for overrides in [
        json!({"auto_clear_threshold_tokens": 150_000, "auto_compact_threshold_tokens": 155_000}),
        json!({"auto_clear_threshold_tokens": 150_000}),
    ] {
        fx.write(
            "skill/daemon/sessions/profiles/orbis-bad.json",
            &json!({
                "schema_version": 1,
                "revision": 2,
                "thread_key": "orbis:bad",
                "updated_at": now.to_rfc3339(),
                "overrides": overrides
            })
            .to_string(),
        );
        let report = evaluate_from_paths(&fx.paths(), now);
        assert_eq!(report.state, PrecedenceState::Blocked, "{report:?}");
        assert_eq!(report.reason, "clear_compact_headroom_violated");
    }
}
