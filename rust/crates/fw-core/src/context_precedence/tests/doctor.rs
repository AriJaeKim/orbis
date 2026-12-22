//! Doctor findings for saved policies, thread profiles and documented examples.
use super::*;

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

/// Save a v3 global policy whose unset fields keep the shipped defaults.
#[test]
fn default_policy_is_checked_against_each_native_limit() {
    let state = |home: &str, native: &str, policy: Option<Value>| {
        let fx = TempFixture::new("default-vs-native");
        if home.ends_with(".json") && home.starts_with("home/") {
            let env = json!({"env": {"CLAUDE_CODE_AUTO_COMPACT_WINDOW": native}});
            fx.write(home, &env.to_string());
        } else if home.starts_with("home/") {
            fx.write(home, &format!("model_auto_compact_token_limit = {native}\n"));
        } else {
            let limit: u64 = native.parse().unwrap();
            let auto_clear = json!({
                "enabled": true, "token_limit": 100_000, "native_compact_limit": limit
            });
            fx.write(home, &json!({"modules": {"auto_clear": auto_clear}}).to_string());
        }
        if let Some(fields) = policy {
            write_policy(&fx, fields);
        }
        let report = evaluate_from_paths(&fx.paths(), fixed_now());
        let conflict = report
            .findings
            .iter()
            .any(|f| f.provider == "orbis" && f.reason == "clear_compact_headroom_violated");
        assert_eq!(conflict, report.state == PrecedenceState::Blocked, "{report:?}");
        (report.state, conflict)
    };
    let blocked = (PrecedenceState::Blocked, true);
    let ok = (PrecedenceState::Ok, false);
    let claude = "home/.claude/settings.json";
    let codex = "home/.codex/config.toml";
    let agy = "skill/hooks-config.json";
    // Each default clear needs its own 40K: Claude 120K, Codex 100K, Antigravity 150K.
    for (home, below, enough) in [
        (claude, "155000", "175000"),
        (claude, "159999", "160000"),
        (codex, "139999", "140000"),
        (agy, "189999", "190000"),
    ] {
        assert_eq!(state(home, below, Some(json!({}))), blocked, "{home} {below}");
        assert_eq!(state(home, enough, Some(json!({}))), ok, "{home} {enough}");
        // Nothing saved yet means the same defaults apply.
        assert_eq!(state(home, below, None), blocked, "{home} {below}");
        assert_eq!(state(home, enough, None), ok, "{home} {enough}");
    }
    // These policies never use the provider defaults.
    for fields in [
        json!({"auto_clear_enabled": false}),
        json!({"auto_clear_threshold_pct": 40}),
        json!({"auto_select_window": false}),
        json!({"context_window_k_tokens": 150}),
        json!({"auto_clear_threshold_tokens": 110_000}),
    ] {
        assert_eq!(state(claude, "155000", Some(fields.clone())), ok, "{fields}");
    }
}

#[test]
fn legacy_overrides_are_forgiven_only_until_a_v3_policy_is_saved() {
    let fx = TempFixture::new("legacy-then-v3");
    let reason = || evaluate_from_paths(&fx.paths(), fixed_now()).reason;
    let legacy_pair =
        json!({"auto_clear_threshold_tokens": 190_000, "auto_compact_threshold_tokens": 155_000});
    write_profile(&fx, "old", legacy_pair, 10_000);
    // The daemon still upgrades this pair on load, so it is not a defect yet.
    assert_eq!(reason(), "context_precedence_ok");
    write_policy(
        &fx,
        json!({"auto_clear_threshold_tokens": 120_000, "auto_compact_threshold_tokens": 175_000}),
    );
    assert_eq!(reason(), "clear_compact_headroom_violated");

    // A lone clear override that fits today is reported once the global limit is lowered.
    write_profile(&fx, "old", json!({"auto_clear_threshold_tokens": 130_000}), 10_000);
    assert_eq!(reason(), "context_precedence_ok");
    write_policy(
        &fx,
        json!({"auto_clear_threshold_tokens": 100_000, "auto_compact_threshold_tokens": 160_000}),
    );
    assert_eq!(reason(), "clear_compact_headroom_violated");
}

#[test]
fn v3_thread_overrides_report_inverted_percentages_and_compact_beyond_window() {
    for (global, overrides, expected) in [
        (
            json!({}),
            json!({"auto_clear_threshold_pct": 80, "auto_compact_threshold_pct": 70}),
            "clear_compact_pct_inverted",
        ),
        // The compact percentage is inherited, and equal is still inverted.
        (
            json!({}),
            json!({"auto_clear_threshold_pct": 85}),
            "clear_compact_pct_inverted",
        ),
        (
            json!({}),
            json!({"auto_clear_threshold_pct": 84}),
            "context_precedence_ok",
        ),
        (
            json!({"context_window_k_tokens": 200}),
            json!({"auto_compact_threshold_tokens": 200_000}),
            "compact_backstop_ge_window",
        ),
        (
            json!({"context_window_k_tokens": 200}),
            json!({"auto_compact_threshold_tokens": 199_000}),
            "context_precedence_ok",
        ),
        // A thread's own compact limit drops an inherited clear limit it cannot fit.
        (
            json!({"auto_clear_threshold_tokens": 120_000, "auto_compact_threshold_tokens": 175_000}),
            json!({"auto_compact_threshold_tokens": 100_000}),
            "context_precedence_ok",
        ),
    ] {
        let fx = TempFixture::new("v3-thread");
        write_policy(&fx, global.clone());
        write_profile(&fx, "a", overrides.clone(), 10_000);
        let report = evaluate_from_paths(&fx.paths(), fixed_now());
        assert_eq!(report.reason, expected, "{global} {overrides}: {report:?}");
    }
}

#[test]
fn overdue_clear_uses_each_threads_provider_default_and_respects_disabled_clear() {
    let warns = |thread: Option<Value>, global: Value, overrides: Value, observed: u64| {
        let fx = TempFixture::new("overdue-default");
        write_policy(&fx, global);
        write_profile(&fx, "a", overrides, observed);
        if let Some(thread) = thread {
            fx.write("skill/daemon/sessions/threads/a.json", &thread.to_string());
        }
        let report = evaluate_from_paths(&fx.paths(), fixed_now());
        report.reason == "thread_over_clear_limit_no_receipt"
    };
    for (provider, model, clear) in [
        ("claude", "claude-opus-5-6", 120_000),
        ("codex", "gpt-6.3-astra", 100_000),
        ("gemini", "gemini-4-neon", 150_000),
        ("claudeAgent", "default", 120_000),
        ("bonsai", "local-model", 120_000),
    ] {
        let thread = || Some(json!({"id": "a", "provider": provider, "model": model}));
        assert!(!warns(thread(), json!({}), json!({}), clear - 1), "{provider}");
        assert!(warns(thread(), json!({}), json!({}), clear), "{provider}");
        let off = json!({"auto_clear_enabled": false});
        assert!(!warns(thread(), off.clone(), json!({}), 199_000), "{provider}");
        assert!(!warns(thread(), json!({}), off.clone(), 199_000), "{provider}");
        // The thread's own switch wins over the global one.
        let on = json!({"auto_clear_enabled": true});
        assert!(warns(thread(), off, on, 199_000), "{provider}");
    }
    // A saved limit still wins over the provider default, and a missing record falls back.
    let saved = json!({"auto_clear_threshold_tokens": 110_000});
    let codex = json!({"id": "a", "provider": "codex", "model": "gpt-6.3-astra"});
    assert!(!warns(Some(codex.clone()), saved.clone(), json!({}), 109_999));
    assert!(warns(Some(codex), saved, json!({}), 110_000));
    assert!(!warns(None, json!({}), json!({}), 119_999));
    assert!(warns(None, json!({}), json!({}), 120_000));
}

#[test]
fn status_report_is_bounded_and_keeps_the_most_severe_findings() {
    let fx = TempFixture::new("status-bound");
    write_policy(&fx, json!({}));
    for i in 0..256 {
        write_profile(&fx, &format!("t{i}"), json!({}), 130_000);
    }
    let bad: Map<String, Value> = (0..1_000)
        .map(|i| (format!("thread-{i}-{}", "x".repeat(200)), json!(170_000)))
        .collect();
    fx.write(
        "skill/hooks-config.json",
        &json!({"modules": {"auto_clear": {
            "enabled": true, "token_limit": 150_000, "native_compact_limit": 190_000,
            "thread_token_limits": bad
        }}})
        .to_string(),
    );
    let report = evaluate_from_paths(&fx.paths(), fixed_now());
    assert_eq!(report.findings.len(), 1_256);
    // `doctor` keeps everything.
    assert_eq!(report.to_json()["findings"].as_array().unwrap().len(), 1_256);

    let status = report.to_status_json();
    assert!(status.to_string().len() < 16 * 1024);
    assert_eq!(status["state"], "blocked");
    assert_eq!(status["reason"], report.reason);
    assert_eq!(status["findings_total"], 1_256);
    let kept = status["findings"].as_array().unwrap();
    assert_eq!(kept.len(), 20);
    assert!(kept.iter().all(|f| f["state"] == "blocked"));
}

#[test]
fn documented_auto_clear_examples_pass_once_enabled() {
    let docs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../docs/HOOKS_AUTOCLEAR.md");
    let text = fs::read_to_string(docs).unwrap().replace("\r\n", "\n");
    let mut hybrid = 0;
    let mut token_only = 0;
    for block in text.split("~~~json\n").skip(1) {
        let block = block.split("\n~~~").next().unwrap();
        // Bare fragments such as `"auto_clear": {...}` are not standalone settings.
        let Ok(example) = serde_json::from_str::<Value>(block) else {
            continue;
        };
        let clear = example.pointer("/modules/auto_clear").unwrap_or(&example);
        if clear.get("token_limit").is_none() {
            continue;
        }
        let mut clear = clear.clone();
        clear["enabled"] = json!(true);
        let fx = TempFixture::new("documented-example");
        fx.write(
            "skill/hooks-config.json",
            &json!({"modules": {"auto_clear": clear}}).to_string(),
        );
        let report = evaluate_from_paths(&fx.paths(), fixed_now());
        if clear["compact_mode"] == "t3_compact" {
            hybrid += 1;
            assert_eq!(report.state, PrecedenceState::Ok, "{block}: {report:?}");
        } else {
            token_only += 1;
            // The provider's own limit is not part of these settings.
            assert_eq!(report.reason, "antigravity_native_limit_unknown", "{block}");
        }
    }
    assert_eq!((hybrid, token_only), (1, 3));
}
