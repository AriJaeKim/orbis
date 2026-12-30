//! The same meter flows from the live refill tick through HTTP status.
use super::*;
use crate::dispatch_eval::ProviderKind;
use chrono::{Duration, Utc};
use fw_core::pacing::burn_plan::{BurnPlan, State};

fn enable_burn(dir: &Path) {
    ToggleStore::new(dir).apply_patch(&serde_json::from_value(json!({
        "provider_pacing":{"codex":{"pre_reset_burn_window_mins":60}},
        "burn_mode":{"codex":true}
    })).unwrap(), 124).unwrap();
}

fn burning_meter(now: chrono::DateTime<Utc>) -> Value {
    let mut meter = meter_at_weekly_pct(now, 15., 4, "weekly");
    meter["five_hour"]["resets_at"] = json!(now + Duration::minutes(30));
    meter
}

#[test]
fn slot_refill_auto_probe_is_read_only_and_consumes_one_sample() {
    let (dir, svc, runner, mut rt) = setup_env(4, json!([]));
    for i in 0..3 {
        queue_item(&dir, "orbis", i);
    }
    let now = Utc::now() - Duration::seconds(1);
    let mut status = json!({"provider_pacing_modes":{"codex":"auto"},
        "meters":{"codex":burning_meter(now)}});
    enable_burn(&dir);
    let first = run_tick(&mut rt, &dir, &status, &svc);
    assert_eq!(first["launched"], 1, "{first}");
    assert_eq!(first["burn_plan"]["codex"]["new_admissions"], 1);
    let t = ToggleStore::new(&dir).load().unwrap();
    let view = burn::published(&dir, &status, &rt.providers, &t, Utc::now());
    assert_eq!(view["codex"]["new_admissions"], 1, "{view}");
    let second = run_tick(&mut rt, &dir, &status, &svc);
    assert_eq!(second["launched"], 0, "{second}");
    let runs = runner.recorded_runs();
    assert_eq!(runs.len(), 1);
    assert!(runs[0].plan.args.iter().any(|a| a == "read-only"));
    let t = ToggleStore::new(&dir).load().unwrap();
    let view = burn::published(&dir, &status, &rt.providers, &t, Utc::now());
    let p = serde_json::from_value::<BurnPlan>(view["codex"].clone()).unwrap();
    assert_eq!(p.new_admissions, 0);
    assert_eq!(p.reserved_weekly_pct, None);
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
        tasks: &[fw_core::pacing::burn_plan::Task::Heavy],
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
            tasks: &[fw_core::pacing::burn_plan::Task::Heavy],
            stream_capacity: 2,
            hosts: &[],
            worker_hours: None,
        },
    );
    assert_eq!(p.state, State::Calibrating);
    assert_eq!(p.observed_pct_per_worker_hr, None);
}

#[test]
fn slot_refill_alias_deadline_applies_through_locked_admission_and_expires_on_rollover() {
    use crate::slot_refill_concurrency::burn_deadline;
    let now = Utc::now();
    let status = json!({"meters":{"codex":meter_at_weekly_pct(now,70.,1,"weekly")}});
    let mut t = ToggleState::default();
    let future = now + Duration::hours(1);
    t.provider_pacing
        .entry("openai".into())
        .or_default()
        .burn_deadline_at = Some(future);
    let modes = json!({"provider_pacing_modes":{"codex":"auto"}});
    let read = |t: &ToggleState| {
        burn::reading(&status, &Value::Null, &modes, t, ProviderKind::Codex, now).unwrap()
    };
    assert_eq!(read(&t).weekly.reserved_pct, None);
    assert_eq!(read(&t).burn_deadline_at, Some(future));
    assert!(pacing::provider_burn_until_on_pace_eligible(
        &status,
        &modes,
        &Value::Null,
        Some(&t),
        "codex",
        now
    ));
    assert_eq!(
        stream_concurrency(&status, &modes, &Value::Null, Some(&t), "codex", false, now),
        StreamConcurrency::Parallel
    );
    let streams = ProviderStreams::read(
        &t,
        None,
        &Value::Null,
        &status,
        &Value::Null,
        Some(40.),
        Some(20.),
    );
    assert!(streams.parallel.contains("codex"));
    assert!(!streams.serial.contains("codex"));
    let past = now - Duration::hours(2);
    t.provider_pacing
        .entry("codex".into())
        .or_default()
        .burn_deadline_at = Some(past);
    assert_eq!(read(&t).burn_deadline_at, Some(past));
    t.provider_pacing.get_mut("codex").unwrap().burn_deadline_at = Some(now - Duration::days(2));
    assert_eq!(
        burn_deadline(&status, Some(&t), "openai", now),
        Some(future)
    );
    t.provider_pacing.remove("openai");
    assert_eq!(read(&t).burn_deadline_at, None);
}

#[test]
fn slot_refill_peer_export_refusal_backs_off_and_starts_the_next_local_task() {
    use crate::auto_policy::{AutoDelegateMode, AutoPolicy, PeerRole};
    let capped = json!([{"project_id":"orbis","max_workers":1}]);
    // A URL fails export with 409. A valid prompt reaches a temporary placement hold (503).
    for (pools, denied, stale) in [
        (json!([]), true, false), (capped.clone(), true, false),
        (capped.clone(), false, false), (capped, false, true),
    ] {
        let (dir, svc, runner, mut rt) = setup_env(4, pools);
        let mut policy = AutoPolicy { auto_delegate_mode: AutoDelegateMode::FullFleet, ..Default::default() };
        policy.peer_roles.insert("linked.example.org".into(), PeerRole::FullWorker);
        rt.store.replace(serde_json::from_value(json!(policy)).unwrap(), 1).unwrap();
        let b = Arc::new(crate::workload_balancer::WorkloadBalancer::new(dir.clone()));
        b.simulated_refused_link();
        rt.failover = Some(b);
        rt.telemetry = Some(Arc::new(ResourceTelemetry::with_host_sample_for_test(32., 17.)));
        let first = Ledger::open(&dir).unwrap().upsert(&Entry {
            repo: "orbis".into(), priority: Some("P0".into()), title: "[portable read-only] Review feature".into(),
            notes: denied.then(|| "Read https://example.org/review".into()), ..Default::default()
        }).unwrap();
        queue_item(&dir, "orbis", 2);
        let db = rusqlite::Connection::open(dir.join("backlog.sqlite3")).unwrap();
        if stale {
            db.execute("INSERT INTO backlog_events(item_id,at,event_kind,detail_json) VALUES (?,?,'auto_refill_reserved','{}')",
                rusqlite::params![first, Utc::now().to_rfc3339()]).unwrap();
        }
        let now = Utc::now() - Duration::seconds(1);
        let status = json!({"snapshot_at":now, "provider_pacing_modes":{"codex":"auto"},
            "meters":{"codex":burning_meter(now)}});
        enable_burn(&dir);
        let result = run_tick(&mut rt, &dir, &status, &svc);
        let failures: i64 = db.query_row(
            "SELECT count(*) FROM backlog_events WHERE item_id=? AND event_kind='auto_refill_failed'",
            [&first], |r| r.get(0)).unwrap();
        assert_eq!(failures, i64::from(denied), "{result}");
        let claimed: i64 = db.query_row(
            "SELECT count(*) FROM backlog_events WHERE item_id=? AND event_kind='auto_refill_claimed'",
            [&first], |r| r.get(0)).unwrap();
        assert_eq!(claimed, i64::from(!stale), "only an orphaned reservation skips the claim");
        assert_eq!(result["launched"], 1, "{result}");
        assert_eq!(result["dispatch_status"], "launched");
        let runs = runner.recorded_runs();
        assert_eq!(runs.len(), 1);
        assert!(!runs[0].run_id.starts_with(&format!("refill-{first}-")));
    }
}

#[test]
fn slot_refill_auto_burn_requires_opt_in_window_and_both_fresh_budgets() {
    let (dir, svc, runner, mut rt) = setup_env(2, json!([]));
    queue_item(&dir, "orbis", 1);
    let now = Utc::now() - Duration::seconds(1);
    let check = |rt: &mut SlotRefillRuntime, meter: Value| {
        let status = json!({"provider_pacing_modes":{"codex":"auto"}, "meters":{"codex":meter}});
        let s = run_tick(rt, &dir, &status, &svc);
        assert_eq!(s["launched"], 0, "{s}");
        let t = ToggleStore::new(&dir).load().unwrap();
        let view = burn::published(&dir, &status, &rt.providers, &t, Utc::now());
        assert_eq!(view["codex"]["state"], "hold", "{view}");
        assert_eq!(view["codex"]["new_admissions"], 0);
    };
    check(&mut rt, burning_meter(now));
    enable_burn(&dir);
    check(&mut rt, meter_at_weekly_pct(now, 15., 4, "weekly"));
    for (field, value) in [
        ("/as_of", json!(now - Duration::hours(1))),
        ("/weekly/pct", json!(85.0)),
        ("/five_hour/pct", json!(85.0)),
        ("/weekly", Value::Null),
        ("/five_hour", Value::Null),
    ] {
        let mut meter = burning_meter(now);
        *meter.pointer_mut(field).unwrap() = value;
        check(&mut rt, meter);
    }
    ToggleStore::new(&dir).apply_patch(&serde_json::from_value(json!({
        "provider_pacing":{"codex":{"reserve_5h_pct":30.0}}
    })).unwrap(), 125).unwrap();
    let mut meter = burning_meter(now);
    meter["five_hour"]["pct"] = json!(70.);
    check(&mut rt, meter);
    assert!(runner.recorded_runs().is_empty());
}

#[test]
fn slot_refill_burn_rejects_light_and_disabled_pins_before_spending_sample() {
    let (dir, svc, runner, mut rt) = setup_env(2, json!([]));
    queue_item(&dir, "orbis", 1);
    enable_burn(&dir);
    let now = Utc::now() - Duration::seconds(1);
    let status = json!({"provider_pacing_modes":{"codex":"auto"},
        "meters":{"codex":burning_meter(now)}});
    for (model, enabled, expected) in [
        ("gpt-6-luna", true, 0),
        ("gpt-6.2-sol", false, 0),
        ("gpt-6.2-sol", true, 1),
    ] {
        let patch = serde_json::from_value(json!({
            "default_schedule_provider":"codex", "default_schedule_model":model,
            "burn_mode_models":{(model):enabled}
        })).unwrap();
        ToggleStore::new(&dir).apply_patch(&patch, 126).unwrap();
        let summary = run_tick(&mut rt, &dir, &status, &svc);
        assert_eq!(summary["launched"], expected, "{model}: {summary}");
        assert_eq!(summary["burn_plan"]["codex"]["new_admissions"], expected);
        assert_eq!(runner.recorded_runs().len(), expected);
    }
}
