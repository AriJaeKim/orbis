use super::*;
use chrono::{Duration, TimeZone};
use serde_json::{Map, json};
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

mod doctor;
mod policy_writes;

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
fn antigravity_registration_requires_an_active_named_pack_on_host_or_t3() {
    for file in [
        "home/.gemini/config/hooks.json",
        "home/.t3/userdata/providers/antigravity/profile/config/hooks.json",
        "home/.t3/userdata/providers/antigravity/profile/antigravity-acp/config/hooks.json",
        "home/.t3/userdata/providers/antigravity/profile/antigravity-acp/hooks.json",
    ] {
        let fx = TempFixture::new("antigravity-registration");
        fx.write("skill/hooks-config.json",
            r#"{"enabled":true,"modules":{"handoff_snapshot":{"enabled":true}}}"#);
        let command = json!({"type": "command",
            "command": r#""/Orbis Bin/fw-hook-shim" --module handoff_snapshot --skill-dir "/skill""#});
        let mut pack = json!({"enabled": false, "Stop": [command], "SessionStart": [command],
            "PreInvocation": [command]});
        let check = |doc: Value| {
            fx.write(file, &doc.to_string());
            evaluate_from_paths(&fx.paths(), fixed_now()).state
        };
        assert_eq!(check(json!({"hooks": {"Stop": [{"hooks": [command]}]}})), PrecedenceState::Blocked);
        assert_eq!(check(json!({"fleet-watch:handoff_snapshot": pack})), PrecedenceState::Blocked);
        let unrelated = json!({"enabled":true, "Stop":[{"type":"command",
            "command":"other-tool --module handoff_snapshot --skill-dir /s"}]});
        assert_eq!(check(json!({"fleet-watch:handoff_snapshot": unrelated})), PrecedenceState::Blocked);
        for cmd in [
            "fw-hook-shim --module handoff_snapshot",
            "fw-hook-shim --module handoff_snapshot --config",
            "fw-hook-shim --module handoff_snapshot --config /x --quiet",
            "fw-hook-shim --config /x --module handoff_snapshot --module handoff_snapshot",
            "fw-hook-shim --module handoff_snapshot --skill-dir \"unterminated",
        ] {
            let invalid = json!({"Stop":[{"command":cmd}]});
            assert_eq!(check(json!({"custom":invalid})), PrecedenceState::Blocked, "{cmd}");
        }
        let windows = json!({"Stop":[{"commandWindows":
            r#""C:\Orbis bin\fw-hook-shim.exe" --config "C:\path with spaces\hooks-config.json" --module handoff_snapshot"#}]});
        let expected = if cfg!(windows) { PrecedenceState::Ok } else { PrecedenceState::Blocked };
        assert_eq!(check(json!({"custom":windows})), expected);
        // An unrelated Windows override replaces the shared snapshot command.
        let mut overridden = command.clone();
        overridden["commandWindows"] = json!("other-tool.exe");
        let expected = if cfg!(windows) { PrecedenceState::Blocked } else { PrecedenceState::Ok };
        assert_eq!(check(json!({"custom":{"Stop":[overridden]}})), expected);
        pack["enabled"] = json!(true);
        assert_eq!(check(json!({"fleet-watch:handoff_snapshot": pack})), PrecedenceState::Ok);
    }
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

fn write_policy(fx: &TempFixture, fields: Value) {
    let mut policy = json!({
        "schema_version": 3,
        "auto_compact_enabled": true,
        "auto_compact_threshold_pct": 85,
        "auto_clear_enabled": true,
        "auto_clear_trigger": "after_task_handoff",
        "auto_clear_threshold_pct": 60
    });
    let extra = fields.as_object().unwrap().clone();
    policy.as_object_mut().unwrap().extend(extra);
    fx.write(
        "skill/daemon/sessions/context-policy.json",
        &json!({"schema_version": 1, "context_policy": policy}).to_string(),
    );
}

fn write_profile(fx: &TempFixture, id: &str, overrides: Value, observed: u64) {
    let observed_at = fixed_now() - Duration::minutes(12);
    fx.write(
        &format!("skill/daemon/sessions/profiles/orbis-{id}.json"),
        &json!({
            "schema_version": 1, "revision": 2, "thread_key": format!("orbis:{id}"),
            "updated_at": observed_at.to_rfc3339(), "overrides": overrides, "bindings": {},
            "runtime": {
                "hysteresis_armed": true, "observed_tokens": observed, "token_source": "reported"
            }
        })
        .to_string(),
    );
}
