//! Unit tests for v0.7.0 F11.1: per-project `RefillMode::BurnUntilOnPace`,
//! multi-provider burn balancing, and `empty_backlog_paused` auto-stop.
use super::*;
use crate::{
    auto_policy::AutoPolicyStore,
    backlog::{Entry, Ledger},
    http::Snapshot,
    resource_telemetry::ResourceTelemetry,
    runner::{SessionService, StubAgentRunner},
    threads::ThreadStore,
};
use super::pacing::{burn_balance_weight, burn_until_on_pace_eligible, select_balanced_provider};
use fw_contract::slot_refill::ProjectPoolsResponse;
use fw_core::maximize_usage::GlidePathPosture;
use std::sync::Arc;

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

fn setup_env(max: u32, pools: Value) -> (std::path::PathBuf, SessionService, Arc<StubAgentRunner>, SlotRefillRuntime) {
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
    ToggleStore::new(&dir).apply_patch(&serde_json::from_value(patch).unwrap(), 123).unwrap();
    (dir, svc, runner, rt)
}

fn queue_item(dir: &Path, repo: &str, i: usize) {
    let path = dir.parent().unwrap().join(format!("{repo}-{i}"));
    assert!(std::process::Command::new("git").args(["init", "-q"]).arg(&path).status().unwrap().success());
    Ledger::open(dir)
        .unwrap()
        .upsert(&Entry {
            repo: repo.into(),
            worktree: Some(path.to_string_lossy().into_owned()),
            title: format!("Implement feature {i}"),
            branch: Some(format!("{repo}-{i}")),
            ..Default::default()
        })
        .unwrap();
}

fn run_tick(rt: &mut SlotRefillRuntime, dir: &Path, status: &Value, svc: &SessionService) -> Value {
    tick(rt, status, Some(epoch_now()), || Some(0), Some(svc), || Some(40.0)).unwrap();
    let doc: Value = serde_json::from_slice(&fs::read(dir.join(OUTPUT_FILE)).unwrap()).unwrap();
    doc["summary"].clone()
}

fn query_pools(dir: &Path, status: &Value, svc: &SessionService) -> ProjectPoolsResponse {
    let toggles = ToggleStore::new(dir);
    let telemetry = ResourceTelemetry::with_host_sample_for_test(40.0, 20.0);
    let snap = Snapshot { status, providers: &Value::Null };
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
    assert!(burn_until_on_pace_eligible(Gate::Allow, false, Some(CatchUp)));
    assert!(!burn_until_on_pace_eligible(Gate::Allow, false, Some(Even)));
    assert!(!burn_until_on_pace_eligible(Gate::Allow, false, Some(StepDown)));
    assert!(!burn_until_on_pace_eligible(Gate::Allow, false, Some(Hold)));
    assert!(!burn_until_on_pace_eligible(Gate::Allow, false, None));

    // With explicit burn override: Allow passes across all postures including Even and Unknown.
    for posture in [Some(CatchUp), Some(Even), Some(StepDown), Some(Hold), None] {
        assert!(burn_until_on_pace_eligible(Gate::Allow, true, posture), "{posture:?}");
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

    let eligible = [("codex", w_codex), ("claude", w_claude), ("antigravity", w_agy)];
    let mut assigned = BTreeMap::new();
    for _ in 0..10 {
        let idx = select_balanced_provider(&eligible, &assigned).unwrap();
        *assigned.entry(eligible[idx].0.to_owned()).or_default() += 1;
    }
    let codex_n = assigned.get("codex").copied().unwrap_or(0);
    let claude_n = assigned.get("claude").copied().unwrap_or(0);
    let agy_n = assigned.get("antigravity").copied().unwrap_or(0);
    assert_eq!(codex_n + claude_n + agy_n, 10);
    assert!(codex_n > claude_n && claude_n > agy_n && agy_n >= 1, "{assigned:?}");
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
        ("catch_up", "normal", Some(meter_at_weekly_pct(now, 20.0, 4, "weekly")), true, true),
        ("even", "normal", Some(meter_at_weekly_pct(now, 57.0, 4, "weekly")), true, false),
        ("step_down", "normal", Some(meter_at_weekly_pct(now, 75.0, 4, "weekly")), true, false),
        ("hold", "normal", Some(meter_at_weekly_pct(now, 90.0, 4, "weekly")), false, false),
        // Missing weekly resets_at => meter is valid for Always, but weekly glide posture is Unknown (fail-closed for BurnUntilOnPace).
        ("unknown", "normal", Some(json!({
            "as_of": now.to_rfc3339(), "ok": true, "stale": false,
            "five_hour": {"pct": 20.0},
            "weekly": {"pct": 35.0}
        })), true, false),
        ("explicit_burn_on_even", "burn", Some(meter_at_weekly_pct(now, 57.0, 4, "weekly")), true, true),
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
            let (dir, svc, runner, mut rt) = setup_env(
                2,
                json!([{"project_id":"orbis","refill_mode":refill_mode}]),
            );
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
    let burn_status = seen.projects.iter().find(|p| p.settings.project_id == "burn-proj").unwrap();
    assert_eq!(json!(burn_status.reason), "empty_backlog_paused");

    // 2. Globally empty backlog with configured pools.
    let (dir, svc, runner, mut rt2) = setup_env(
        4,
        json!([{"project_id":"orbis","refill_mode":"always"}]),
    );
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
    assert_eq!(runs.len(), 4, "expected all 4 slots filled across burn-eligible providers");
    let codex_runs = runs.iter().filter(|r| r.provider.as_str() == "codex").count();
    let claude_runs = runs.iter().filter(|r| r.provider.as_str() == "claude").count();
    assert!(
        codex_runs >= 1 && claude_runs >= 1,
        "expected balanced multi-provider dispatch, got codex={codex_runs}, claude={claude_runs}"
    );
}
