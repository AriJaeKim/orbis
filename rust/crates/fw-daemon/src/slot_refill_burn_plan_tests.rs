//! The same meter flows from the live refill tick through HTTP status.
use super::*;
use crate::dispatch_eval::ProviderKind;
use chrono::{Duration, Utc};
use fw_core::pacing::burn_plan::{BurnPlan, State};

#[test]
fn slot_refill_auto_probe_is_read_only_and_consumes_one_sample() {
    let (dir, svc, runner, mut rt) = setup_env(4, json!([]));
    for i in 0..3 {
        queue_item(&dir, "orbis", i);
    }
    let now = Utc::now() - Duration::seconds(1);
    let mut status = json!({"provider_pacing_modes":{"codex":"auto"},
        "meters":{"codex":meter_at_weekly_pct(now,15.0,4,"weekly")}});
    let first = run_tick(&mut rt, &dir, &status, &svc);
    assert_eq!(first["launched"], 1, "{first}");
    let second = run_tick(&mut rt, &dir, &status, &svc);
    assert_eq!(second["launched"], 0, "{second}");
    let runs = runner.recorded_runs();
    assert_eq!(runs.len(), 1);
    assert!(runs[0].plan.args.iter().any(|a| a == "read-only"));
    let t = ToggleStore::new(&dir).load().unwrap();
    let view = burn::published(&dir, &status, &rt.providers, &t, Utc::now());
    let p = serde_json::from_value::<BurnPlan>(view["codex"].clone()).unwrap();
    assert_eq!(p.new_admissions, 0);
    assert_eq!(view["claude"]["state"], "hold");
    // Advance the meter independently of tick count. Very small, positive
    // deltas on the stub's actual run interval put one worker below target.
    let m = &mut status["meters"]["codex"];
    m["five_hour_per_weekly_pct"] = json!(1.0);
    for i in 1..=2 {
        status["meters"]["codex"]["as_of"] = json!(Utc::now());
        status["meters"]["codex"]["weekly"]["pct"] = json!(15.0 + f64::from(i) * 1e-10);
        let summary = run_tick(&mut rt, &dir, &status, &svc);
        let plan = &summary["burn_plan"]["codex"];
        if i == 1 {
            assert_eq!(plan["state"], "maintain", "{summary}");
        } else {
            assert_eq!(plan["state"], "burn", "{summary}");
            assert_eq!(summary["launched"], 1, "{summary}");
        }
    }
    assert_eq!(runner.recorded_runs().len(), 2);
    assert_eq!(run_tick(&mut rt, &dir, &status, &svc)["launched"], 0);
}

#[test]
fn slot_refill_pacing_checks_conflicting_windows_and_uses_operator_deadline() {
    let (dir, _, _, rt) = setup_env(2, json!([]));
    let now = Utc::now();
    let mut status = json!({"meters":{"codex":meter_at_weekly_pct(now,25.,4,"weekly")}});
    let store = ToggleStore::new(&dir);
    let end = now + Duration::hours(7);
    let patch = |at: Value| {
        store
            .apply_patch(
                &serde_json::from_value(json!({
                    "provider_pacing":{"codex":{"mode":"auto","burn_deadline_at":at}}
                }))
                .unwrap(),
                123,
            )
            .unwrap()
    };
    patch(json!(end));
    let t = store.load().unwrap();
    let read = |s: &Value| {
        burn::reading(
            s,
            &rt.providers,
            &pacing_modes(s, &Value::Null, &t),
            &t,
            ProviderKind::Codex,
            now,
        )
    };
    let r = read(&status).unwrap();
    assert_eq!(r.burn_deadline_at, Some(end));
    assert!(r.weekly.reset_at > end);
    status["meters"]["codex"]["secondary"] = status["meters"]["codex"]["weekly"].clone();
    status["meters"]["codex"]["secondary"]["pct"] = json!(30.);
    assert!(read(&status).is_none());
    status["meters"]["codex"]
        .as_object_mut()
        .unwrap()
        .remove("secondary");
    status["meters"]["codex"]["five_hour"]["stale"] = json!(true);
    assert!(read(&status).is_none());
    status["meters"]["codex"]["five_hour"] = Value::Null;
    assert!(read(&status).is_none());
    patch(Value::Null);
    assert_eq!(
        store.load().unwrap().provider_pacing["codex"].burn_deadline_at,
        None
    );
}

#[test]
fn slot_refill_pacing_unattributed_usage_never_teaches_a_rate() {
    let now = Utc::now();
    let mut history = fw_core::pacing::burn_plan::History::default();
    let meter = meter_at_weekly_pct(now, 30., 4, "weekly");
    let status = json!({"meters":{"codex":meter}});
    let t = ToggleState::default();
    let mut reading = burn::reading(
        &status,
        &Value::Null,
        &Value::Null,
        &t,
        ProviderKind::Codex,
        now,
    )
    .unwrap();
    let input = fw_core::pacing::burn_plan::Demand {
        active: 0,
        heavy_tasks: 1,
        light_tasks: 0,
        stream_capacity: 2,
        hosts: &[],
        worker_hours: None,
    };
    let _ = history.plan(now, reading, input);
    reading.observed_at += Duration::minutes(1);
    reading.weekly.used_pct += 1.;
    let p = history.plan(
        reading.observed_at,
        reading,
        fw_core::pacing::burn_plan::Demand {
            active: 1,
            heavy_tasks: 1,
            light_tasks: 0,
            stream_capacity: 2,
            hosts: &[],
            worker_hours: None,
        },
    );
    assert_eq!(p.state, State::Calibrating);
    assert_eq!(p.observed_pct_per_worker_hr, None);
}
