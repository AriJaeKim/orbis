use super::*;
use serde_json::json;

pub(super) fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-06T18:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

pub(super) fn healthy_meters(claude_5h: f64, codex_5h: f64, agy_5h: f64) -> Value {
    json!({
        "meters": {
            "claude": {
                "ok": true,
                "stale": false,
                "as_of": "2026-12-06T17:58:00Z",
                "five_hour": { "pct": claude_5h },
                "seven_day": { "pct": 35.0 }
            },
            "codex": {
                "ok": true,
                "stale": false,
                "as_of": "2026-12-06T17:58:00Z",
                "five_hour": { "pct": codex_5h, "window_min": 300 },
                "weekly": { "pct": 30.0, "window_min": 10080 }
            },
            "gemini": {
                "ok": true,
                "stale": false,
                "as_of": "2026-12-06T17:58:00Z",
                "primary": { "pct": agy_5h, "window_min": 300 },
                "secondary": { "pct": 25.0, "window_min": 10080 }
            }
        }
    })
}

pub(super) fn req(task_kind: TaskKind, risk_level: RiskLevel) -> DispatchEvalRequest {
    DispatchEvalRequest {
        task_kind,
        risk_level,
        scope_size: None,
        author_provider: None,
        reviewer_family: None,
        touched_paths: None,
        touches_ml: None,
        prompt_context: None,
    }
}

#[test]
fn never_hold_only_skips_meter_pacing() {
    let request = req(TaskKind::Implementation, RiskLevel::Medium);
    let reason = |snapshot: &Value| {
        evaluate_at(&request, snapshot, &json!({}), None, now())
            .considered_providers.into_iter()
            .find(|row| row.provider == ProviderKind::Claude).unwrap().reason
    };
    let mut snapshot = healthy_meters(20.0, 10.0, 10.0);
    snapshot["meters"]["claude"]["pacing_mode"] = json!("hold");
    assert_eq!(reason(&snapshot), "provider_pacing_hold");
    for mode in ["never_hold", "never_hold_slow", "never_hold_auto"] {
        snapshot["provider_pacing_modes"] = json!({"anthropic":mode});
        assert_eq!(reason(&snapshot), "eligible", "{mode}");
    }
    snapshot["meters"]["claude"]["hold"] = json!(true);
    assert_eq!(reason(&snapshot), "provider_pacing_hold");
    let mut capped = healthy_meters(85.0, 10.0, 10.0);
    capped["provider_pacing_modes"] = json!({"claude":"never_hold"});
    assert_eq!(reason(&capped), "hard_cap");
}

#[test]
fn pre_reset_burn_changes_dispatch_only_with_known_remaining_quota() {
    let request = req(TaskKind::Implementation, RiskLevel::Medium);
    let providers = json!({});
    let at = now();
    let deadline_s = (DEFAULT_PRE_RESET_BURN_WINDOW_MINS as f64 * SECONDS_PER_MINUTE) as i64;
    let at_s = at.timestamp();
    let window = |used| {
        let mut snapshot = healthy_meters(used, 10.0, 10.0);
        snapshot["meters"]["claude"]["as_of"] = json!(at_s);
        snapshot["meters"]["claude"]["five_hour"]["resets_at_epoch"] = json!(at_s + deadline_s);
        snapshot["meters"]["claude"]["seven_day"]["resets_at_epoch"] =
            json!(at_s + deadline_s + 1);
        snapshot
    };
    let inspect = |snapshot: &Value| {
        let decision = evaluate_at(&request, snapshot, &providers, None, at);
        let claude = decision
            .considered_providers
            .iter()
            .find(|row| row.provider == ProviderKind::Claude)
            .unwrap();
        let report = pre_reset_burn_status(snapshot, &providers, at);
        (
            decision.provider,
            claude.reason.clone(),
            report["providers"]["claude"]["pre_reset_burn_active"].clone(),
        )
    };

    let active = window(84.5);
    assert_eq!(
        inspect(&active),
        (Some(ProviderKind::Claude), "eligible".into(), json!(true))
    );
    let mut outside = window(90.0);
    outside["meters"]["claude"]["five_hour"]["resets_at_epoch"] = json!(at_s + deadline_s + 1);
    let (provider, reason, status) = inspect(&outside);
    assert_ne!(provider, Some(ProviderKind::Claude));
    assert_eq!(
        (reason.as_str(), status),
        ("hard_cap", json!(false))
    );

    let mut disabled = window(90.0);
    disabled["provider_pre_reset_burn_windows"] = json!({"claude": 0});
    let (_, reason, status) = inspect(&disabled);
    assert_eq!(
        (reason.as_str(), status),
        ("hard_cap", json!(false))
    );

    let mut missing = window(90.0);
    missing["meters"]["claude"]["five_hour"]["resets_at_epoch"] = Value::Null;
    let (_, reason, status) = inspect(&missing);
    assert_eq!(
        (reason.as_str(), status),
        ("hard_cap", Value::Null)
    );

    let mut conflicting_reset = window(90.0);
    conflicting_reset["meters"]["claude"]["five_hour"]["resets_at"] = json!(at_s + deadline_s + 2);
    let (_, reason, status) = inspect(&conflicting_reset);
    assert_eq!((reason.as_str(), status), ("hard_cap", Value::Null));

    let mut stale = window(90.0);
    stale["meters"]["claude"]["stale"] = json!(true);
    let (_, reason, status) = inspect(&stale);
    assert_eq!((reason.as_str(), status), ("stale_telemetry", Value::Null));

    let (_, reason, status) = inspect(&window(QUOTA_EXHAUSTED_PCT));
    assert_eq!((reason.as_str(), status), ("hard_cap", json!(false)));

    let mut held = window(90.0);
    held["provider_pacing_modes"] = json!({"anthropic": "hold"});
    let (_, reason, status) = inspect(&held);
    assert_eq!(
        (reason.as_str(), status),
        ("provider_pacing_hold", json!(false))
    );
}

#[test]
fn declared_risk_markers_and_aliases_are_active_on_both_path_styles() {
    for marker in HIGH_RISK_PATH_MARKERS.into_iter().chain([
        "neon-merge", "gate-queue", "oauth2", "uninstall", "autoupdate",
    ]) {
        let windows = format!(r"SRC\{}\main.rs", marker.to_uppercase());
        assert!(is_high_risk_path(&windows), "{windows}");
        assert!(is_high_risk_path(&format!("src/{marker}.rs")), "{marker}");
    }
    assert!(!is_high_risk_path("gate/queue.rs"));
}

#[test]
fn high_risk_path_auto_escalates_to_flagship_high() {
    let snap = healthy_meters(20.0, 40.0, 50.0);
    for path in [
        "rust/crates/fw-daemon/src/updater.rs",
        "desktop/src-tauri/src/updates.rs",
        "scripts/self_update.ps1",
        "src/release/publish.rs",
        "scripts/rollback.ps1",
        ".claude/hooks/pre_tool.py",
        "src/auth/bearer.rs",
        "scripts/worker-secrets.ps1",
        "scripts/install.ps1",
        "tools/install.py",
        "scripts/install_daemon.ps1",
        "src/installer/mod.rs",
        "C:\\Users\\example\\.claude\\c-watchdog\\neon_merge.py",
        "tools/gate_queue.py",
        "db/migrations/0042_add_users.sql",
        "deploy/cloudflare.toml",
    ] {
        let mut r = req(TaskKind::Fix, RiskLevel::Low);
        r.scope_size = Some(ScopeSize::Small);
        r.touched_paths = Some(vec![path.to_owned()]);

        let decision = evaluate_at(&r, &snap, &json!({}), None, now());
        assert!(decision.allowed, "path {path}");
        assert_eq!(decision.effective_risk, RiskLevel::High, "path {path}");
        assert!(decision.escalated_risk, "path {path}");
        assert_eq!(decision.effort, Some(EffortLevel::High), "path {path}");
        assert!(
            matches!(
                decision.model.as_deref(),
                Some("claude-opus-5-6" | "gpt-6.3-astra" | "gemini-helium")
            ),
            "unexpected model for {path}: {:?}",
            decision.model
        );
    }

    // Unrelated `author.rs`, `updated_at.rs`, and `installments.rs` must NOT falsely trigger markers.
    assert!(!is_high_risk_path("src/models/author.rs"));
    assert!(!is_high_risk_path("src/updated_at.rs"));
    assert!(!is_high_risk_path("src/billing/installments.rs"));

    let mut installments_req = req(TaskKind::Fix, RiskLevel::Low);
    installments_req.scope_size = Some(ScopeSize::Small);
    installments_req.touched_paths = Some(vec!["src/billing/installments.rs".to_owned()]);
    let installments_decision =
        evaluate_at(&installments_req, &snap, &json!({}), None, now());
    assert!(installments_decision.allowed);
    assert_eq!(installments_decision.effective_risk, RiskLevel::Low);
    assert!(!installments_decision.escalated_risk);
}

#[test]
fn mechanical_small_fix_selects_lightweight_or_bonsai_instead_of_flagship() {
    // Without Bonsai online -> picks lightweight cloud model (lowest utilization).
    let snap = healthy_meters(45.0, 50.0, 15.0);
    let mut r = req(TaskKind::Mechanical, RiskLevel::Low);
    r.scope_size = Some(ScopeSize::Small);
    let decision = evaluate_at(&r, &snap, &json!({}), None, now());
    assert!(decision.allowed);
    assert!(!decision.escalated_risk);
    assert_eq!(decision.provider, Some(ProviderKind::Antigravity));
    assert_eq!(decision.model.as_deref(), Some("gemini-4-hydrogen"));
    assert_eq!(decision.effort, Some(EffortLevel::Low));
    assert_eq!(
        decision.fallback,
        Some(FallbackRoute {
            provider: ProviderKind::Claude,
            model: "claude-haiku-5-5".to_owned(),
            effort: EffortLevel::Low,
        })
    );

    // Low-risk small fix with Codex having most headroom -> gpt-6-luna low.
    let snap_codex = healthy_meters(60.0, 10.0, 70.0);
    let mut fix_req = req(TaskKind::Fix, RiskLevel::Low);
    fix_req.scope_size = Some(ScopeSize::Small);
    let d_codex = evaluate_at(&fix_req, &snap_codex, &json!({}), None, now());
    assert!(d_codex.allowed);
    assert_eq!(d_codex.provider, Some(ProviderKind::Codex));
    assert_eq!(d_codex.model.as_deref(), Some("gpt-6-luna"));
    assert_eq!(d_codex.effort, Some(EffortLevel::Low));

    // With Bonsai online -> prefers unmetered local bonsai-2.5-27b with cloud fallback.
    let mut snap_bonsai = healthy_meters(45.0, 50.0, 15.0);
    snap_bonsai["meters"]["bonsai"] = json!({
        "ok": true,
        "stale": false,
        "online": true,
        "as_of": "2026-12-06T17:59:00Z"
    });
    let d_bonsai = evaluate_at(&r, &snap_bonsai, &json!({}), None, now());
    assert!(d_bonsai.allowed);
    assert_eq!(d_bonsai.provider, Some(ProviderKind::Bonsai));
    assert_eq!(d_bonsai.model.as_deref(), Some("bonsai-2.5-27b"));
    assert_eq!(d_bonsai.effort, Some(EffortLevel::Low));
    assert_eq!(
        d_bonsai.fallback.as_ref().map(|f| f.provider),
        Some(ProviderKind::Antigravity)
    );
}

#[test]
fn medium_complexity_selects_midweight_models() {
    let snap = healthy_meters(20.0, 20.0, 20.0);
    let r = req(TaskKind::Implementation, RiskLevel::Medium);
    let d = evaluate_at(&r, &snap, &json!({}), None, now());
    assert!(d.allowed);
    assert_eq!(d.effort, Some(EffortLevel::High));
    assert!(matches!(
        d.model.as_deref(),
        Some("gemini-helium" | "gpt-6.2-sol" | "claude-sonnet-5-6")
    ));
}

#[test]
fn worker_cap_applies_to_orchestrators_reviews_and_both_windows() {
    for kind in [TaskKind::Review, TaskKind::Implementation, TaskKind::Verification] {
        for window in ["five_hour", "seven_day"] {
            let mut snap = healthy_meters(5., 10., 15.);
            snap["meters"]["claude"][window]["pct"] = json!(85.);
            let d = evaluate_for_tier(&req(kind, RiskLevel::Medium), &snap, &json!({}),
                None, now(), TierSelection { is_orchestrator: true, ..Default::default() }, |_| true);
            assert!(d.allowed);
            assert_ne!(d.provider, Some(ProviderKind::Claude));
            assert!(d.eligible_fallbacks.iter().all(|f| f.provider != ProviderKind::Claude));
            assert_eq!(d.considered_providers[0].reason, "hard_cap");
        }
    }
}

#[test]
fn blind_review_never_recommends_author_provider() {
    // Author has the lowest utilization (5%), yet must be excluded.
    let snap = healthy_meters(5.0, 60.0, 70.0);
    let mut r = req(TaskKind::BlindReview, RiskLevel::Medium);
    r.author_provider = Some(ProviderKind::Claude);
    assert!(!evaluate_at(&r, &snap, &json!({}), None, now()).allowed);
    r.reviewer_family = Some(ProviderKind::Codex);

    let d = evaluate_at(&r, &snap, &json!({}), None, now());
    assert!(d.allowed);
    assert_ne!(d.provider, Some(ProviderKind::Claude));
    assert_eq!(d.provider, Some(ProviderKind::Codex));
    assert_eq!(d.model.as_deref(), Some(ASTRA_MODEL));
    assert_eq!(d.effort, Some(EffortLevel::Medium));
    assert!(d.fallback.is_none());
    assert!(d.eligible_fallbacks.is_empty());
    let claude = d
        .considered_providers
        .iter()
        .find(|c| c.provider == ProviderKind::Claude)
        .unwrap();
    assert!(!claude.eligible);
    assert_eq!(claude.reason, "blind_review_same_provider");

    // When only author_provider has live telemetry, fail closed instead of picking author.
    let solo = json!({
        "meters": {
            "claude": {
                "ok": true,
                "stale": false,
                "as_of": "2026-12-06T17:58:00Z",
                "five_hour": { "pct": 10.0 },
                "seven_day": { "pct": 10.0 }
            }
        }
    });
    let d_solo = evaluate_at(&r, &solo, &json!({}), None, now());
    assert!(!d_solo.allowed);
    assert!(d_solo.provider.is_none());
}

#[test]
fn blind_review_holds_when_author_provider_omitted_or_null() {
    let snap = healthy_meters(5.0, 60.0, 70.0);

    for raw in [
        r#"{"task_kind":"blind_review","risk_level":"medium"}"#,
        r#"{"task_kind":"blind_review","risk_level":"medium","author_provider":null}"#,
    ] {
        let r: DispatchEvalRequest = serde_json::from_str(raw).unwrap();
        assert!(r.author_provider.is_none());
        let d = evaluate_at(&r, &snap, &json!({}), None, now());
        assert!(!d.allowed, "blind_review without author_provider must hold");
        assert_eq!(d.reason, "missing_author_provider");
        assert!(d.provider.is_none());
        assert!(d.fallback.is_none());
        assert!(
            d.considered_providers
                .iter()
                .all(|c| !c.eligible && c.reason == "missing_author_provider"),
            "all providers must be marked ineligible with missing_author_provider"
        );
    }

    // Same fixture with author_provider = "claude" -> only the assigned Codex family.
    let r_claude: DispatchEvalRequest = serde_json::from_str(
        r#"{"task_kind":"blind_review","risk_level":"medium","author_provider":"claude","reviewer_family":"codex"}"#,
    )
    .unwrap();
    let d_claude = evaluate_at(&r_claude, &snap, &json!({}), None, now());
    assert!(d_claude.allowed);
    assert_eq!(d_claude.provider, Some(ProviderKind::Codex));
    assert!(d_claude.fallback.is_none());
    assert!(d_claude.eligible_fallbacks.is_empty());
    let claude = d_claude
        .considered_providers
        .iter()
        .find(|c| c.provider == ProviderKind::Claude)
        .unwrap();
    assert!(!claude.eligible);
    assert_eq!(claude.reason, "blind_review_same_provider");
}

#[test]
fn ordinary_review_without_author_provider_routes_normally() {
    let snap = healthy_meters(5.0, 60.0, 70.0);
    let r: DispatchEvalRequest =
        serde_json::from_str(r#"{"task_kind":"review","risk_level":"medium"}"#).unwrap();
    assert!(r.author_provider.is_none());
    let d = evaluate_at(&r, &snap, &json!({}), None, now());
    assert!(d.allowed);
    assert_eq!(d.provider, Some(ProviderKind::Claude));
    assert_eq!(
        d.fallback.as_ref().map(|f| f.provider),
        Some(ProviderKind::Codex)
    );
}

#[test]
fn unknown_stale_demo_telemetry_fails_closed_never_zero() {
    let cases = [
        ("empty snapshot", json!({})),
        (
            "ok false",
            json!({"meters": {"claude": {"ok": false, "five_hour": {"pct": 0.0}}}}),
        ),
        (
            "stale flag",
            json!({"meters": {"claude": {"ok": true, "stale": true, "five_hour": {"pct": 5.0}}}}),
        ),
        (
            "old as_of timestamp",
            json!({"meters": {"codex": {"ok": true, "stale": false, "as_of": "2026-12-06T17:00:00Z", "five_hour": {"pct": 5.0}}}}),
        ),
        (
            "future as_of timestamp",
            json!({"meters": {"codex": {"ok": true, "stale": false, "as_of": "2026-12-06T19:00:00Z", "five_hour": {"pct": 5.0}}}}),
        ),
        (
            "reset_passed window",
            json!({"meters": {"claude": {"ok": true, "stale": false, "as_of": "2026-12-06T17:58:00Z", "five_hour": {"pct": 5.0, "reset_passed": true}}}}),
        ),
        (
            "missing session pct",
            json!({"meters": {"claude": {"ok": true, "stale": false, "as_of": "2026-12-06T17:58:00Z", "seven_day": {"pct": 5.0}}}}),
        ),
        (
            "negative pct",
            json!({"meters": {"claude": {"ok": true, "stale": false, "as_of": "2026-12-06T17:58:00Z", "five_hour": {"pct": -1.0}}}}),
        ),
        (
            "demo snapshot",
            json!({"demo": true, "meters": {"claude": {"ok": true, "stale": false, "five_hour": {"pct": 1.0}}}}),
        ),
        (
            "demo meter source",
            json!({"meters": {"claude": {"ok": true, "stale": false, "source": "demo", "five_hour": {"pct": 1.0}}}}),
        ),
    ];

    for (label, snap) in cases {
        let d = evaluate_at(
            &req(TaskKind::Implementation, RiskLevel::Low),
            &snap,
            &json!({}),
            None,
            now(),
        );
        assert!(!d.allowed, "case '{label}' must fail closed");
        assert!(d.provider.is_none(), "case '{label}'");
    }
}

#[test]
fn critical_host_ram_holds_dispatch_including_bonsai() {
    let mut snap = healthy_meters(10.0, 10.0, 10.0);
    snap["meters"]["bonsai"] = json!({"ok": true, "stale": false, "online": true});
    let critical = snapshot_from_bytes(1000, 80).unwrap(); // 92% used
    assert_eq!(critical.pressure, MemoryPressure::Critical);

    let mut r = req(TaskKind::Mechanical, RiskLevel::Low);
    r.scope_size = Some(ScopeSize::Small);
    let d = evaluate_at(&r, &snap, &json!({}), Some(critical), now());
    assert!(!d.allowed);
    assert_eq!(d.reason, "host_ram_critical");
    assert!(
        d.considered_providers
            .iter()
            .all(|c| !c.eligible && c.reason == "host_ram_critical")
    );
}

#[test]
fn gemini_4_blocked_is_never_recommended_for_any_input() {
    let snap = healthy_meters(95.0, 95.0, 5.0);
    for task_kind in [
        TaskKind::Review,
        TaskKind::BlindReview,
        TaskKind::Implementation,
        TaskKind::Fix,
        TaskKind::Mechanical,
        TaskKind::Research,
        TaskKind::Verification,
    ] {
        for risk_level in [RiskLevel::Low, RiskLevel::Medium, RiskLevel::High] {
            for scope in [ScopeSize::Small, ScopeSize::Medium, ScopeSize::Large] {
                let r = DispatchEvalRequest {
                    task_kind,
                    risk_level,
                    scope_size: Some(scope),
                    author_provider: None,
                    reviewer_family: None,
                    touched_paths: None,
                    touches_ml: None,
                    prompt_context: None,
                };
                let d = evaluate_at(&r, &snap, &json!({}), None, now());
                assert_ne!(d.model.as_deref(), Some("gemini-4-blocked"));
                if let Some(fb) = &d.fallback {
                    assert_ne!(fb.model, "gemini-4-blocked");
                }
                for c in &d.considered_providers {
                    assert_ne!(c.model.as_deref(), Some("gemini-4-blocked"));
                }
            }
        }
    }
}

pub(super) fn codex_from_app_server(reply: Value) -> Value {
    let zone = crate::clock::Zone::utc();
    let now_s = now().timestamp() as f64 - 120.0;
    crate::meters::codex_meter(&Ok(reply), &zone, now_s)
}

mod windows;
mod availability;
