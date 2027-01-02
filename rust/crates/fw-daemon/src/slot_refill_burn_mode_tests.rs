//! Unit tests for v0.7.0 F11.1: per-project `RefillMode::BurnUntilOnPace`,
//! multi-provider burn balancing, and `empty_backlog_paused` auto-stop.
use super::pacing::{
    burn_balance_weight, burn_until_on_pace_eligible, provider_burn_until_on_pace_eligible,
    select_balanced_provider,
};
use super::*;
use crate::{
    auto_policy::AutoPolicyStore,
    backlog::{Entry, Ledger},
    http::Snapshot,
    resource_telemetry::ResourceTelemetry,
    runner::{SessionService, StubAgentRunner},
    threads::ThreadStore,
};
use fw_contract::slot_refill::ProjectPoolsResponse;
use fw_core::maximize_usage::GlidePathPosture;
use std::sync::Arc;

#[path = "slot_refill_burn_plan_tests.rs"]
mod pacing_contract;

fn meter_at_weekly_pct(
    now: chrono::DateTime<chrono::Utc>,
    weekly_pct: f64,
    elapsed_days: i64,
    weekly_key: &str,
) -> Value {
    let session_reset = (now + chrono::Duration::hours(3)).to_rfc3339();
    let weekly_reset = (now + chrono::Duration::days(7 - elapsed_days)).to_rfc3339();
    json!({
        "as_of": now.to_rfc3339(),
        "ok": true,
        "stale": false,
        "five_hour": {"pct": 20.0, "window_min": 300, "resets_at": session_reset},
        weekly_key: {"pct": weekly_pct, "window_min": 10_080, "resets_at": weekly_reset}
    })
}

fn setup_env(
    max: u32,
    pools: Value,
) -> (
    std::path::PathBuf,
    SessionService,
    Arc<StubAgentRunner>,
    SlotRefillRuntime,
) {
    let root = crate::storage::tests::temp_root("burn-refill-mode");
    let dir = root.join("daemon");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        root.join("config.json"),
        r#"{"slot_refill":{"dynamic_scaling_enabled":false,"max_heavy_local":4}}"#,
    )
    .unwrap();
    let runner = Arc::new(StubAgentRunner::new());
    let svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
    let mut rt = SlotRefillRuntime::new(AutoPolicyStore::new(&dir));
    rt.sample_cpu = || Some(20.0);
    let patch = json!({"engine_settings":{
        "disk_free_gb":50, "tailscale_enabled":false, "tailscale_hosts":"",
        "phone_https_bridge":false, "parallel_streams":null,
        "slot_refill":{"enabled":true, "min_active_streams":1, "max_active_streams":max,
            "max_ram_pct":85, "project_pools":pools, "host_guards":[]},
        "limits":{"max_concurrent_agents":null, "max_open_prs":null, "max_backlog_items":null}
    }});
    ToggleStore::new(&dir)
        .apply_patch(&serde_json::from_value(patch).unwrap(), 123)
        .unwrap();
    (dir, svc, runner, rt)
}

fn queue_item(dir: &Path, repo: &str, i: usize) {
    let path = dir.parent().unwrap().join(format!("{repo}-{i}"));
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&path)
            .status()
            .unwrap()
            .success()
    );
    Ledger::open(dir)
        .unwrap()
        .upsert(&Entry {
            repo: repo.into(),
            worktree: Some(path.to_string_lossy().into_owned()),
            title: format!("[read-only] Review feature {i}"),
            branch: Some(format!("{repo}-{i}")),
            ..Default::default()
        })
        .unwrap();
}

fn run_tick(rt: &mut SlotRefillRuntime, dir: &Path, status: &Value, svc: &SessionService) -> Value {
    tick(
        rt,
        &status.clone().into(),
        Some(epoch_now()),
        || Some(0),
        Some(svc),
        || Some(40.0),
    )
    .unwrap();
    let doc: Value = serde_json::from_slice(&fs::read(dir.join(OUTPUT_FILE)).unwrap()).unwrap();
    doc["summary"].clone()
}

fn query_pools(dir: &Path, status: &Value, svc: &SessionService) -> ProjectPoolsResponse {
    let toggles = ToggleStore::new(dir);
    let telemetry = ResourceTelemetry::with_host_sample_for_test(40.0, 20.0);
    let snap = Snapshot {
        status: &status.clone().into(),
        providers: &Value::Null,
    };
    let services = pools::Services {
        toggles: Some(&toggles),
        sessions: Some(svc),
        web: None,
        live: None,
        balancer: None,
        telemetry: Some(&telemetry),
    };
    let resp = pools::respond(None, &snap, &services);
    assert_eq!(resp.status, 200);
    serde_json::from_slice(&resp.body).unwrap()
}

#[test]
fn burn_until_on_pace_matrix_across_all_postures_and_explicit_burn() {
    use GlidePathPosture::{CatchUp, Even, Hold, StepDown};
    use ProviderGateDecision as Gate;

    // Without explicit burn: ONLY CatchUp under Allow is eligible; everything else fails closed.
    assert!(burn_until_on_pace_eligible(
        Gate::Allow,
        false,
        Some(CatchUp)
    ));
    assert!(!burn_until_on_pace_eligible(Gate::Allow, false, Some(Even)));
    assert!(!burn_until_on_pace_eligible(
        Gate::Allow,
        false,
        Some(StepDown)
    ));
    assert!(!burn_until_on_pace_eligible(Gate::Allow, false, Some(Hold)));
    assert!(!burn_until_on_pace_eligible(Gate::Allow, false, None));

    // With explicit burn override: Allow passes across all postures including Even and Unknown.
    for posture in [Some(CatchUp), Some(Even), Some(StepDown), Some(Hold), None] {
        assert!(
            burn_until_on_pace_eligible(Gate::Allow, true, posture),
            "{posture:?}"
        );
    }

    // Hard provider gates (Hold / StepDown) ALWAYS fail closed, even with explicit burn.
    for gate in [Gate::Hold, Gate::StepDown] {
        for explicit_burn in [false, true] {
            for posture in [Some(CatchUp), Some(Even), None] {
                assert!(!burn_until_on_pace_eligible(gate, explicit_burn, posture));
            }
        }
    }
}

#[test]
fn burn_balance_weight_and_select_balanced_provider_distribute_by_deficit_and_headroom() {
    let w_codex = burn_balance_weight(Some(-40.0), Some(10.0)); // deficit 40, headroom 90 -> 125
    let w_claude = burn_balance_weight(Some(-20.0), Some(30.0)); // deficit 20, headroom 70 -> 75
    let w_agy = burn_balance_weight(Some(-5.0), Some(50.0)); // deficit 5, headroom 50 -> 35
    assert!(w_codex > w_claude && w_claude > w_agy);

    let eligible = [
        ("codex", w_codex),
        ("claude", w_claude),
        ("antigravity", w_agy),
    ];
    let mut assigned = BTreeMap::new();
    for _ in 0..10 {
        let idx = select_balanced_provider(&eligible, &assigned).unwrap();
        *assigned.entry(eligible[idx].0.to_owned()).or_default() += 1;
    }
    let codex_n = assigned.get("codex").copied().unwrap_or(0);
    let claude_n = assigned.get("claude").copied().unwrap_or(0);
    let agy_n = assigned.get("antigravity").copied().unwrap_or(0);
    assert_eq!(codex_n + claude_n + agy_n, 10);
    assert!(
        codex_n > claude_n && claude_n > agy_n && agy_n >= 1,
        "{assigned:?}"
    );
}

#[test]
fn burn_until_on_pace_live_tick_admits_catch_up_and_explicit_burn_refuses_others() {
    let now = chrono::Utc::now();
    // 4 days elapsed (~57.1% of 7-day week):
    // - 20% weekly => CatchUp (gap ~ -37%)
    // - 57% weekly => Even (gap ~ 0%)
    // - 75% weekly => StepDown (gap ~ +18%)
    // - 90% weekly => Hold (over hard cap)
    // - missing weekly => Unknown (fail-closed)
    let cases = [
        (
            "catch_up",
            "normal",
            Some(meter_at_weekly_pct(now, 20.0, 4, "weekly")),
            true,
            true,
        ),
        (
            "even",
            "normal",
            Some(meter_at_weekly_pct(now, 57.0, 4, "weekly")),
            true,
            false,
        ),
        (
            "step_down",
            "normal",
            Some(meter_at_weekly_pct(now, 75.0, 4, "weekly")),
            true,
            false,
        ),
        (
            "hold",
            "normal",
            Some(meter_at_weekly_pct(now, 90.0, 4, "weekly")),
            false,
            false,
        ),
        // Missing weekly resets_at => meter is valid for Always, but weekly glide posture is Unknown (fail-closed for BurnUntilOnPace).
        (
            "unknown",
            "normal",
            Some(json!({
                "as_of": now.to_rfc3339(), "ok": true, "stale": false,
                "five_hour": {"pct": 20.0},
                "weekly": {"pct": 35.0}
            })),
            true,
            false,
        ),
        (
            "explicit_burn_on_even",
            "burn",
            Some(meter_at_weekly_pct(now, 57.0, 4, "weekly")),
            true,
            true,
        ),
    ];

    for (label, mode, meter, always_should_launch, burn_should_launch) in cases {
        let status = json!({
            "provider_pacing_modes": {"codex": mode},
            "meters": {"codex": meter}
        });
        for (refill_mode, expect_launch) in [
            ("always", always_should_launch),
            ("burn_until_on_pace", burn_should_launch),
        ] {
            let (dir, svc, runner, mut rt) =
                setup_env(2, json!([{"project_id":"orbis","refill_mode":refill_mode}]));
            queue_item(&dir, "orbis", 0);
            run_tick(&mut rt, &dir, &status, &svc);
            let launched = runner.recorded_runs().len();
            assert_eq!(
                launched > 0,
                expect_launch,
                "case={label} refill_mode={refill_mode} launched={launched}"
            );
        }
    }
}

#[test]
fn empty_backlog_paused_auto_stop_per_project_and_globally() {
    let now = chrono::Utc::now();
    let status = json!({
        "provider_pacing_modes": {"codex": "normal"},
        "meters": {"codex": meter_at_weekly_pct(now, 20.0, 4, "weekly")}
    });

    // 1. Per-project: burn-proj has zero queued work while always-proj has work.
    let (dir, svc, _runner, _rt) = setup_env(
        4,
        json!([
            {"project_id":"always-proj","refill_mode":"always"},
            {"project_id":"burn-proj","refill_mode":"burn_until_on_pace"}
        ]),
    );
    queue_item(&dir, "always-proj", 0);
    let seen = query_pools(&dir, &status, &svc);
    assert!(!seen.empty_backlog_paused);
    let burn_status = seen
        .projects
        .iter()
        .find(|p| p.settings.project_id == "burn-proj")
        .unwrap();
    assert_eq!(json!(burn_status.reason), "empty_backlog_paused");

    // 2. Globally empty backlog with configured pools.
    let (dir, svc, runner, mut rt2) =
        setup_env(4, json!([{"project_id":"orbis","refill_mode":"always"}]));
    let summary = run_tick(&mut rt2, &dir, &status, &svc);
    assert_eq!(summary["dispatch_status"], "empty_backlog_paused");
    assert_eq!(summary["empty_backlog_paused"], true);
    assert_eq!(summary["launched"], 0);
    assert!(runner.recorded_runs().is_empty());
    let seen = query_pools(&dir, &status, &svc);
    assert!(seen.empty_backlog_paused);
    assert_eq!(json!(seen.projects[0].reason), "empty_backlog_paused");

    // 3. Globally empty backlog with no configured pools (elastic = false).
    let (dir, svc, runner, mut rt3) = setup_env(4, json!([]));
    let summary = run_tick(&mut rt3, &dir, &status, &svc);
    assert_eq!(summary["dispatch_status"], "empty_backlog_paused");
    assert_eq!(summary["empty_backlog_paused"], true);
    assert!(runner.recorded_runs().is_empty());
}

#[test]
fn burn_mode_multi_provider_balancing_spreads_live_refills_across_eligible_providers() {
    let now = chrono::Utc::now();
    // Both codex and claude are in CatchUp (behind weekly pace) at day 4 (~57% elapsed).
    let status = json!({
        "provider_pacing_modes": {"codex": "normal", "claude": "normal"},
        "meters": {
            "codex": meter_at_weekly_pct(now, 15.0, 4, "weekly"),
            "claude": meter_at_weekly_pct(now, 25.0, 4, "seven_day")
        }
    });
    let (dir, svc, runner, mut rt) = setup_env(
        4,
        json!([{"project_id":"orbis","refill_mode":"burn_until_on_pace"}]),
    );
    for i in 0..4 {
        queue_item(&dir, "orbis", i);
    }
    for _ in 0..6 {
        run_tick(&mut rt, &dir, &status, &svc);
        if runner.recorded_runs().len() >= 4 {
            break;
        }
    }
    let runs = runner.recorded_runs();
    assert_eq!(
        runs.len(),
        4,
        "expected all 4 slots filled across burn-eligible providers"
    );
    let codex_runs = runs
        .iter()
        .filter(|r| r.provider.as_str() == "codex")
        .count();
    let claude_runs = runs
        .iter()
        .filter(|r| r.provider.as_str() == "claude")
        .count();
    assert!(
        codex_runs >= 1 && claude_runs >= 1,
        "expected balanced multi-provider dispatch, got codex={codex_runs}, claude={claude_runs}"
    );
}

#[test]
fn burn_mode_does_not_promote_gateway_demoted_high_weight_provider_over_healthy() {
    use crate::dispatch_eval::{ProviderKind, TaskKind};
    use crate::model_registry::{ModelRegistry, WorkerOutcome};

    let now = chrono::Utc::now();
    // Codex has much larger deficit/weight (5% weekly) than Claude (35% weekly),
    // but Codex is gateway-demoted after two consecutive HTTP 502 failures.
    let status = json!({
        "provider_pacing_modes": {"codex": "normal", "claude": "normal"},
        "meters": {
            "codex": meter_at_weekly_pct(now, 5.0, 4, "weekly"),
            "claude": meter_at_weekly_pct(now, 35.0, 4, "seven_day")
        }
    });
    let (dir, svc, runner, mut rt) = setup_env(
        3,
        json!([{"project_id":"orbis","refill_mode":"burn_until_on_pace"}]),
    );
    let registry = ModelRegistry::new(&dir);
    let now_ms = now.timestamp_millis();
    let fail_502 = WorkerOutcome {
        http_status: 502,
        success: false,
        accepted: None,
        latency_ms: Some(100),
        input_tokens: None,
        cached_tokens: None,
        output_tokens: None,
    };
    registry
        .record_worker(
            "gw-fail-1",
            ProviderKind::Codex,
            "gpt-6.3-astra",
            TaskKind::Implementation,
            now_ms - 2_000,
            &fail_502,
        )
        .unwrap();
    registry
        .record_worker(
            "gw-fail-2",
            ProviderKind::Codex,
            "gpt-6.3-astra",
            TaskKind::Implementation,
            now_ms - 1_000,
            &fail_502,
        )
        .unwrap();

    for i in 0..3 {
        queue_item(&dir, "orbis", i);
    }
    for _ in 0..6 {
        run_tick(&mut rt, &dir, &status, &svc);
        if runner.recorded_runs().len() >= 3 {
            break;
        }
    }
    let runs = runner.recorded_runs();
    assert_eq!(runs.len(), 3);
    assert!(
        runs.iter().all(|r| r.provider.as_str() == "claude"),
        "demoted codex must never leapfrog healthy claude: {:?}",
        runs.iter().map(|r| r.provider.as_str()).collect::<Vec<_>>()
    );
}

#[test]
fn always_project_preserves_primary_router_order_without_burn_balancing() {
    let now = chrono::Utc::now();
    // Both codex and claude are CatchUp; codex has lower utilization so primary router prefers codex.
    let status = json!({
        "provider_pacing_modes": {"codex": "normal", "claude": "normal"},
        "meters": {
            "codex": meter_at_weekly_pct(now, 10.0, 4, "weekly"),
            "claude": meter_at_weekly_pct(now, 25.0, 4, "seven_day")
        }
    });
    let (dir, svc, runner, mut rt) =
        setup_env(4, json!([{"project_id":"orbis","refill_mode":"always"}]));
    for i in 0..4 {
        queue_item(&dir, "orbis", i);
    }
    for _ in 0..6 {
        run_tick(&mut rt, &dir, &status, &svc);
        if runner.recorded_runs().len() >= 4 {
            break;
        }
    }
    let runs = runner.recorded_runs();
    assert_eq!(runs.len(), 4);
    assert!(
        runs.iter().all(|r| r.provider.as_str() == "codex"),
        "Always project must preserve primary router order: {:?}",
        runs.iter().map(|r| r.provider.as_str()).collect::<Vec<_>>()
    );
}

#[test]
fn resting_burn_until_on_pace_project_with_queued_work_reports_no_launchable_work() {
    let now = chrono::Utc::now();
    let status = json!({
        "provider_pacing_modes": {"codex": "normal"},
        "meters": {"codex": meter_at_weekly_pct(now, 20.0, 4, "weekly")}
    });
    let (dir, svc, _runner, mut rt) = setup_env(
        2,
        json!([
            {"project_id":"burn-proj","refill_mode":"burn_until_on_pace"},
            {"project_id":"other","refill_mode":"always"}
        ]),
    );
    // Queue an unlaunchable item (missing git worktree) for burn-proj.
    Ledger::open(&dir)
        .unwrap()
        .upsert(&Entry {
            repo: "burn-proj".into(),
            worktree: Some(
                dir.parent()
                    .unwrap()
                    .join("missing-burn-wt")
                    .to_string_lossy()
                    .into_owned(),
            ),
            title: "Unlaunchable burn task".into(),
            branch: Some("burn-0".into()),
            ..Default::default()
        })
        .unwrap();
    queue_item(&dir, "other", 0);

    let summary = run_tick(&mut rt, &dir, &status, &svc);
    assert_eq!(summary["unlaunchable_projects"], json!(["burn-proj"]));
    let seen = query_pools(&dir, &status, &svc);
    let burn_status = seen
        .projects
        .iter()
        .find(|p| p.settings.project_id == "burn-proj")
        .unwrap();
    assert_eq!(burn_status.queued_demand, 1);
    assert_eq!(json!(burn_status.reason), "no_launchable_work");
}

#[test]
fn multi_pass_one_slot_ticks_seed_burn_assigned_from_live_active_workers() {
    let now = chrono::Utc::now();
    // Similar CatchUp weights across codex (15% weekly) and claude (25% weekly).
    let status = json!({
        "provider_pacing_modes": {"codex": "normal", "claude": "normal"},
        "meters": {
            "codex": meter_at_weekly_pct(now, 15.0, 4, "weekly"),
            "claude": meter_at_weekly_pct(now, 25.0, 4, "seven_day")
        }
    });
    let (dir, svc, runner, mut rt) = setup_env(
        1,
        json!([{"project_id":"orbis","refill_mode":"burn_until_on_pace"}]),
    );
    for i in 0..4 {
        queue_item(&dir, "orbis", i);
    }
    // Open exactly 1 new slot per tick so each tick launches 1 worker while prior workers stay live.
    for max in 1..=4u32 {
        let patch = json!({"engine_settings":{
            "disk_free_gb":50, "tailscale_enabled":false, "tailscale_hosts":"",
            "phone_https_bridge":false, "parallel_streams":null,
            "slot_refill":{"enabled":true, "min_active_streams":1, "max_active_streams":max,
                "max_ram_pct":85, "project_pools":[{"project_id":"orbis","refill_mode":"burn_until_on_pace"}],
                "host_guards":[]},
            "limits":{"max_concurrent_agents":null, "max_open_prs":null, "max_backlog_items":null}
        }});
        ToggleStore::new(&dir)
            .apply_patch(
                &serde_json::from_value(patch).unwrap(),
                123 + i64::from(max),
            )
            .unwrap();
        run_tick(&mut rt, &dir, &status, &svc);
        assert_eq!(runner.recorded_runs().len(), max as usize);
    }
    let runs = runner.recorded_runs();
    let codex_runs = runs
        .iter()
        .filter(|r| r.provider.as_str() == "codex")
        .count();
    let claude_runs = runs
        .iter()
        .filter(|r| r.provider.as_str() == "claude")
        .count();
    assert_eq!(codex_runs + claude_runs, 4);
    assert!(
        codex_runs >= 1 && claude_runs >= 1,
        "1-slot ticks must seed burn_assigned from live workers, got codex={codex_runs}, claude={claude_runs}"
    );
}

#[test]
fn dropped_candidates_do_not_skew_burn_assigned_balancing() {
    let now = chrono::Utc::now();
    // Codex has higher weight (~127) than Claude (~102), so first valid candidate must go to codex.
    let status = json!({
        "provider_pacing_modes": {"codex": "normal", "claude": "normal"},
        "meters": {
            "codex": meter_at_weekly_pct(now, 15.0, 4, "weekly"),
            "claude": meter_at_weekly_pct(now, 25.0, 4, "seven_day")
        }
    });
    let (dir, svc, runner, mut rt) = setup_env(
        1,
        json!([{"project_id":"orbis","refill_mode":"burn_until_on_pace"}]),
    );
    // First item in priority order fails checkout check (missing worktree); second item is valid.
    Ledger::open(&dir)
        .unwrap()
        .upsert(&Entry {
            repo: "orbis".into(),
            priority: Some("P0".into()),
            worktree: Some(
                dir.parent()
                    .unwrap()
                    .join("missing-drop-wt")
                    .to_string_lossy()
                    .into_owned(),
            ),
            title: "Broken checkout task".into(),
            branch: Some("orbis-bad".into()),
            ..Default::default()
        })
        .unwrap();
    queue_item(&dir, "orbis", 1);

    run_tick(&mut rt, &dir, &status, &svc);
    let runs = runner.recorded_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(
        runs[0].provider.as_str(),
        "codex",
        "dropped P0 candidate must not advance burn_assigned past codex"
    );
}

/// Codex four days into its week with 20% of the 5h window used, plus reservations.
fn codex_status(
    now: chrono::DateTime<chrono::Utc>,
    weekly_pct: f64,
    mode: &str,
    reserved: &[(&str, f64)],
) -> Value {
    let mut meter = meter_at_weekly_pct(now, weekly_pct, 4, "weekly");
    for &(key, pct) in reserved {
        meter[key] = json!(pct);
    }
    json!({"provider_pacing_modes": {"codex": mode}, "meters": {"codex": meter}})
}

fn streams(status: &Value) -> ProviderStreams {
    ProviderStreams::read(
        &ToggleState::default(),
        None,
        &Value::Null,
        status,
        &Value::Null,
        None,
        None,
    )
}

fn admits(status: &Value, now: chrono::DateTime<chrono::Utc>) -> bool {
    let t = ToggleState::default();
    provider_burn_until_on_pace_eligible(status, status, &Value::Null, Some(&t), "codex", now)
}

#[test]
fn burn_headroom_is_finite_and_counts_reserved_work_in_both_windows() {
    let now = chrono::Utc::now();
    // Caps are 85: weekly has 85 - 20 = 65 points of room, as does the 5h window.
    let open = streams(&codex_status(now, 20.0, "normal", &[]));
    assert_eq!(open.burn_eligible_headroom(Some(0)), 65);
    let short = streams(&codex_status(
        now,
        20.0,
        "normal",
        &[("outstanding_5h_reservations", 55.0)],
    ));
    assert_eq!(short.burn_eligible_headroom(Some(0)), 10);
}

#[test]
fn burn_headroom_sums_accounts_once_across_aliases() {
    let now = chrono::Utc::now();
    let status = json!({
        "provider_pacing_modes": {"gemini": "normal", "antigravity": "normal"},
        "meters": {
            "antigravity": meter_at_weekly_pct(now, 20.0, 4, "weekly"),
            "codex": meter_at_weekly_pct(now, 35.0, 4, "weekly"),
        }
    });
    let seen = streams(&status);
    assert!(seen.burn_eligible.contains("gemini") && seen.burn_eligible.contains("antigravity"));
    assert_eq!(seen.burn_eligible_headroom(Some(0)), 65 + 50);
}

#[test]
fn burn_routing_never_spends_another_accounts_headroom() {
    let now = chrono::Utc::now();
    // The 5h cap is 85 with 20 used: codex has room for 1 worker, claude for 3.
    let mut codex = meter_at_weekly_pct(now, 15.0, 4, "weekly");
    codex["outstanding_5h_reservations"] = json!(64.0);
    let mut claude = meter_at_weekly_pct(now, 15.0, 4, "seven_day");
    claude["outstanding_5h_reservations"] = json!(62.0);
    let status = json!({
        "provider_pacing_modes": {"codex": "burn", "claude": "burn"},
        "meters": {"codex": codex, "claude": claude}
    });
    let seen = streams(&status);
    assert_eq!(seen.burn_room.get("codex"), Some(&1));
    assert_eq!(seen.burn_room.get("claude"), Some(&3));
    let (dir, svc, runner, mut rt) = setup_env(
        4,
        json!([{"project_id":"orbis","refill_mode":"burn_until_on_pace"}]),
    );
    for i in 0..4 {
        queue_item(&dir, "orbis", i);
    }
    run_tick(&mut rt, &dir, &status, &svc);
    let runs = runner.recorded_runs();
    let count = |provider: &str| {
        runs.iter()
            .filter(|r| r.provider.as_str() == provider)
            .count()
    };
    assert_eq!((count("codex"), count("claude")), (1, 3));
}

#[test]
fn catch_up_mode_cannot_admit_burn_after_the_schmitt_release() {
    let now = chrono::Utc::now();
    let later = |seconds: i64| now + chrono::Duration::seconds(seconds);
    // Four days in, even pace is ~57.1: the observed gap stays negative throughout.
    let seen = |weekly_pct: f64, reserved: f64, seconds: i64| {
        let status = codex_status(
            now,
            weekly_pct,
            "catch_up",
            &[("reserved_weekly_pct", reserved)],
        );
        let burn = streams(&status);
        let admitted = admits(&status, later(seconds));
        assert_eq!(
            burn.parallel.contains("codex"),
            burn.burn_eligible.contains("codex")
        );
        admitted
    };
    assert!(seen(20.0, 0.0, 0));
    assert!(
        !seen(56.5, 0.0, 1),
        "observed gap -0.6 is past the -1 release"
    );
    assert!(!seen(20.0, 0.0, 2), "cooling down");
    assert!(seen(20.0, 0.0, 400));
    assert!(!seen(50.0, 7.0, 401), "reservations predict a gap of -0.1");
}

#[test]
fn smith_prediction_counts_reservations_against_pace_and_caps() {
    let now = chrono::Utc::now();
    // Each call is a separate provider history, so clear the latch with a new thread.
    let admitted = |mode: &'static str, reserved: &'static [(&'static str, f64)]| {
        std::thread::spawn(move || {
            let status = codex_status(now, 20.0, mode, reserved);
            (
                admits(&status, now),
                streams(&status).burn_eligible.contains("codex"),
            )
        })
        .join()
        .unwrap()
    };
    assert_eq!(admitted("normal", &[]), (true, true));
    // 20 + 40 reserved is past even pace (57), so catch-up does not start.
    assert_eq!(
        admitted("normal", &[("reserved_weekly_pct", 40.0)]),
        (false, false)
    );
    assert_eq!(
        admitted("burn", &[("reserved_weekly_pct", 40.0)]),
        (true, true)
    );
    // A window filled by reservations refuses explicit burn as well.
    assert_eq!(
        admitted("burn", &[("reserved_weekly_pct", 65.0)]),
        (false, false)
    );
    assert_eq!(
        admitted("burn", &[("outstanding_5h_reservations", 65.0)]),
        (false, false)
    );
}

#[test]
fn schmitt_latch_holds_inside_the_band_releases_on_pace_and_cools_down() {
    let now = chrono::Utc::now();
    let later = |seconds: i64| now + chrono::Duration::seconds(seconds);
    let at = |weekly_pct: f64, seconds: i64| {
        admits(
            &codex_status(now, weekly_pct, "normal", &[]),
            later(seconds),
        )
    };
    assert!(at(20.0, 0));
    assert!(at(55.0, 1), "gap -2 is held during the dwell");
    assert!(!at(60.0, 2), "past even pace releases at once");
    assert!(!at(20.0, 3), "cooling down");
    assert!(at(20.0, 400));
    assert!(!at(55.0, 701), "gap -2 releases after the dwell");
}

#[test]
fn schmitt_latch_trips_as_soon_as_the_gate_closes() {
    let now = chrono::Utc::now();
    assert!(admits(&codex_status(now, 20.0, "normal", &[]), now));
    assert!(!admits(&codex_status(now, 90.0, "normal", &[]), now));
    assert!(
        !admits(&codex_status(now, 20.0, "normal", &[]), now),
        "cooling down after the trip"
    );
}

#[test]
fn select_balanced_provider_weighs_live_workers_without_overflow() {
    let eligible = [("codex", 60), ("claude", 20)];
    let held = |codex: u64, claude: u64| {
        BTreeMap::from([("codex".into(), codex), ("claude".into(), claude)])
    };
    assert_eq!(select_balanced_provider(&eligible, &held(0, 0)), Some(0));
    assert_eq!(select_balanced_provider(&eligible, &held(3, 0)), Some(1));
    assert_eq!(
        select_balanced_provider(&eligible, &held(u64::MAX, u64::MAX)),
        Some(0)
    );
}
