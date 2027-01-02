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
fn w18_membership_refill_checks_opening_including_weekly_only_codex() {
    let now = Utc::now();
    let at = now - Duration::seconds(60);
    let mut status = json!({"snapshot_at":now, "meters":{"codex":burning_meter(at)}});
    let read = |s: &Value| burn::reading(s, &Value::Null, &Value::Null, &ToggleState::default(), ProviderKind::Codex, now);
    let meter = &mut status["meters"]["codex"];
    meter["checked_at"] = json!(now);
    meter["five_hour"]["resets_at"] = json!(at + Duration::hours(5));
    assert!(read(&status).is_some());
    status["meters"]["codex"]["five_hour"]["resets_at"] = json!(at + Duration::hours(5) + Duration::seconds(1));
    assert!(read(&status).is_none());
    let meter = &mut status["meters"]["codex"];
    meter["five_hour"] = Value::Null;
    meter["five_hour_applicable"] = json!(false);
    meter["advertised_min"] = json!([10_080]);
    meter["plan_type"] = json!("pro");
    meter["weekly"]["resets_at"] = json!(at + Duration::days(7));
    assert!(matches!(read(&status).unwrap().five_hour, fw_core::pacing::burn_plan::ShortWindow::WeeklyOnly));
    status["meters"]["codex"]["weekly"]["resets_at"] = json!(at + Duration::days(7) + Duration::seconds(1));
    assert!(read(&status).is_none());
}

#[test]
fn w18_peer_attribution_between_ticks_blocks_old_sample_baseline_and_replay() {
    let (dir, svc, runner, mut rt) = setup_env(4, json!([]));
    enable_burn(&dir);
    queue_item(&dir, "orbis", 1);
    // This cached observation predates the peer even with a delayed refill tick.
    let at = Utc::now() - Duration::seconds(5);
    let mut status = json!({"provider_pacing_modes":{"codex":"auto"},
        "meters":{"codex":burning_meter(at)}});
    // An already settled claim disappears during refresh, before planning.
    rt.peers.track("settled", "linked", "parent", "openai");
    assert_eq!(run_tick(&mut rt, &dir, &status, &svc)["launched"], 0);
    assert_eq!(rt.peers.len(), 0);
    assert!(rt.peers.dirty("codex"));
    status["meters"]["codex"]["as_of"] = json!(Utc::now());
    assert_eq!(run_tick(&mut rt, &dir, &status, &svc)["launched"], 0);
    assert!(!rt.peers.dirty("codex"));
    assert_eq!(run_tick(&mut rt, &dir, &status, &svc)["launched"], 0);
    status["meters"]["codex"]["as_of"] = json!(Utc::now());
    assert_eq!(run_tick(&mut rt, &dir, &status, &svc)["launched"], 1);
    assert_eq!(runner.recorded_runs().len(), 1);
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
        burn_deadline(&status, &Value::Null, Some(&t), "openai", now),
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
    enable_burn(&dir);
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

#[test]
fn slot_refill_inactive_burn_keeps_ordinary_refill() {
    for mode in ["normal", "never_hold", "never_hold_auto", "never_hold_slow", "auto", "catch_up"] {
        let (dir, svc, runner, mut rt) = setup_env(2, json!([]));
        queue_item(&dir, "orbis", 1);
        enable_burn(&dir);
        let pct = if mode == "catch_up" { 58. } else { 15. };
        let status = json!({"provider_pacing_modes":{"codex":mode},
            "meters":{"codex":meter_at_weekly_pct(Utc::now(), pct, 4, "weekly")}});
        let s = run_tick(&mut rt, &dir, &status, &svc);
        assert_eq!(runner.recorded_runs().len(), 1, "{mode}: {s}");
        assert_eq!(s["burn_plan"]["codex"]["reason_codes"], json!(["burn_inactive"]), "{mode}: {s}");
        if mode == "never_hold" || mode == "never_hold_auto" {
            assert!(s["parallel_providers"].as_array().unwrap().contains(&json!("codex")), "{mode}: {s}");
        }
    }
}

#[test]
fn slot_refill_inactive_burn_preserves_auto_pool_posture() {
    for (pct, expected_runs) in [(15., 1), (57., 0)] {
        let (dir, svc, runner, mut rt) = setup_env(2,
            json!([{"project_id":"orbis","refill_mode":"burn_until_on_pace"}]));
        queue_item(&dir, "orbis", 1);
        enable_burn(&dir);
        let status = json!({"provider_pacing_modes":{"codex":"auto"},
            "meters":{"codex":meter_at_weekly_pct(Utc::now(), pct, 4, "weekly")}});
        let s = run_tick(&mut rt, &dir, &status, &svc);
        assert_eq!(runner.recorded_runs().len(), expected_runs, "{pct}: {s}");
        assert_eq!(s["parallel_providers"].as_array().unwrap().contains(&json!("codex")),
            expected_runs > 0, "{pct}: {s}");
    }
}

#[test]
fn slot_refill_deadline_launches_outside_window_and_estop_wins() {
    let (dir, svc, runner, mut rt) = setup_env(2, json!([]));
    queue_item(&dir, "orbis", 1);
    enable_burn(&dir);
    let now = Utc::now();
    ToggleStore::new(&dir).apply_patch(&serde_json::from_value(json!({
        "provider_pacing":{"codex":{"mode":"normal","burn_deadline_at":now + Duration::hours(1)}}
    })).unwrap(), 125).unwrap();
    let status = json!({"meters":{"codex":meter_at_weekly_pct(now, 15., 4, "weekly")}});
    let s = run_tick(&mut rt, &dir, &status, &svc);
    assert_eq!(s["burn_plan"]["codex"]["new_admissions"], 1, "{s}");
    assert_eq!(runner.recorded_runs().len(), 1);
    assert!(s["parallel_providers"].as_array().unwrap().contains(&json!("codex")));
    crate::estop::engage(&dir, None, Utc::now()).unwrap();
    let t = ToggleStore::new(&dir).load().unwrap();
    let view = burn::published(&dir, &status, &rt.providers, &t, Utc::now());
    assert_eq!(view["codex"]["reason_codes"], json!([crate::estop::BLOCKED]));
}

#[test]
fn slot_refill_final_meter_drift_holds_only_the_changed_provider() {
    for mixed in [false, true] {
        let (dir, svc, runner, mut rt) = setup_env(3,
            json!([{"project_id":"orbis","refill_mode":"burn_until_on_pace"}]));
        let now = Utc::now() - Duration::seconds(1);
        let mut status = json!({"provider_pacing_modes":{"codex":"auto"},
            "meters":{"codex":burning_meter(now)}});
        enable_burn(&dir);
        if mixed {
            status["meters"]["claude"] = burning_meter(now);
            status["provider_pacing_modes"]["claude"] = json!("auto");
            ToggleStore::new(&dir).apply_patch(&serde_json::from_value(json!({
                "provider_pacing":{"claude":{"pre_reset_burn_window_mins":60}},
                "burn_mode":{"claude":true}
            })).unwrap(), 125).unwrap();
        }
        for i in 0..3 { queue_item(&dir, "orbis", i); }
        let updates = rt.meters.clone();
        let mut calls = 0;
        tick(&mut rt, &status.clone().into(), Some(epoch_now()), || {
            calls += 1;
            // Initial occupancy, then claim and locked admission for each launch.
            if calls == if mixed { 5 } else { 3 } {
                let mut latest = status.clone();
                for meter in latest["meters"].as_object_mut().unwrap().values_mut() {
                    meter["weekly"]["pct"] = json!(16.);
                }
                updates.publish(&latest, Some(epoch_now()));
            }
            Some(0)
        }, Some(&svc), || Some(40.)).unwrap();
        let doc: Value = serde_json::from_slice(&fs::read(dir.join(OUTPUT_FILE)).unwrap()).unwrap();
        let runs = runner.recorded_runs();
        assert_eq!(runs.len(), usize::from(mixed), "{calls}: {doc}");
        let plans = &doc["summary"]["burn_plan"];
        if mixed {
            let first = runs[0].provider.as_str();
            assert_eq!(plans[first]["new_admissions"], 1, "{doc}");
            let held = if first == "codex" { "claude" } else { "codex" };
            assert!(plans[held].is_null(), "{calls}: {doc}");
        } else {
            assert_eq!(doc["summary"]["dispatch_status"], "provider_held", "{doc}");
            assert!(doc["candidates"].as_array().unwrap().is_empty());
        }
    }
}

#[test]
fn slot_refill_excluded_models_advance_the_scan_before_checkout() {
    let (dir, svc, runner, mut rt) = setup_env(1, json!([]));
    queue_item(&dir, "orbis", 1);
    let db = Connection::open(dir.join("backlog.sqlite3")).unwrap();
    let page = routing::CLASSIFICATIONS_PER_PHASE as i64;
    db.execute("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<?1)
        INSERT INTO backlog_items(repo,title,priority,status,worktree,created_at,updated_at)
        SELECT 'excluded-'||i,title,'P0','todo',worktree,created_at,updated_at
        FROM backlog_items,n WHERE seq=1", [page]).unwrap();
    enable_burn(&dir);
    let pin = |model: &str| {
        ToggleStore::new(&dir).apply_patch(&serde_json::from_value(json!({
            "default_schedule_provider":"codex", "default_schedule_model":model
        })).unwrap(), 126).unwrap();
    };
    pin("gpt-6-luna");
    let status = json!({"provider_pacing_modes":{"codex":"auto"},
        "meters":{"codex":burning_meter(Utc::now() - Duration::seconds(1))}});
    let first = run_tick(&mut rt, &dir, &status, &svc);
    assert_eq!(first["launched"], 0);
    assert_eq!(rt.cursor, Some(("P0".into(), page + 1)));
    pin("gpt-6.2-sol");
    let next = run_tick(&mut rt, &dir, &status, &svc);
    assert_eq!(next["launched"], 1, "{next}");
    assert_eq!(runner.recorded_runs().len(), 1);
}

#[test]
fn slot_refill_model_specific_burn_goal_restricts_models_and_blocks_disallowed_models() {
    let now = Utc::now();
    let future = (now + Duration::hours(2)).to_rfc3339();
    let status = json!({
        "provider_pacing_modes": {"codex": "auto"},
        "meters": {"codex": meter_at_weekly_pct(now, 40.0, 2, "weekly")}
    });
    let providers = json!({});

    // (a) Model-specific burn goal on gpt-6.3-astra admits ONLY gpt-6.3-astra, not unrelated codex models.
    let mut t = ToggleState::default();
    t.burn_goals.insert(
        "gpt-6.3-astra".into(),
        crate::toggles::BurnTimeGoal {
            enabled: true,
            mode: crate::toggles::BurnGoalMode::ByDeadline,
            target_reset_at: Some(future.clone()),
            target_pct: 95.0,
            note: None,
        },
    );
    let allow = burn::filter_models(&t, &status, &Value::Null, &providers);
    assert!(allow("codex", "gpt-6.3-astra"), "goal model must be admitted");
    assert!(!allow("codex", "gpt-6.2-sol"), "unrelated model on same provider must not be admitted");
    assert!(!allow("codex", "gpt-6-luna"), "disallowed model must not be admitted");

    // (b) Burn goal on a disallowed model (gpt-6-luna) never activates burn mode or parallel refill.
    let mut disallowed = ToggleState::default();
    disallowed.burn_goals.insert(
        "gpt-6-luna".into(),
        crate::toggles::BurnTimeGoal {
            enabled: true,
            mode: crate::toggles::BurnGoalMode::ByDeadline,
            target_reset_at: Some(future),
            target_pct: 95.0,
            note: None,
        },
    );
    let streams = ProviderStreams::read(
        &disallowed,
        None,
        &Value::Null,
        &status,
        &providers,
        Some(40.0),
        Some(20.0),
    );
    assert!(!streams.parallel.contains("codex"), "disallowed model goal must not activate parallel burn");
    assert!(!streams.burn_eligible.contains("codex"), "disallowed model goal must not mark provider burn-eligible");
}

#[test]
fn slot_refill_refusal_limits_the_next_healthy_batch_and_replay() {
    // A fixed pool targets one worker and would mask the adaptive ceiling.
    let (dir, svc, runner, mut rt) = setup_env(
        4,
        json!([{"project_id":"orbis","refill_mode":"always"}]),
    );
    for i in 0..4 {
        queue_item(&dir, "orbis", i);
    }
    let at = Utc::now() - Duration::seconds(10);
    let mut status = json!({
        "provider_pacing_modes":{"codex":"normal"},
        "meters":{"codex":meter_at_weekly_pct(at, 15., 4, "weekly")}
    });
    status["meters"]["codex"]["limit_reached"] = json!("rate_limit_reached");
    assert_eq!(run_tick(&mut rt, &dir, &status, &svc)["launched"], 0);
    status["meters"]["codex"]["limit_reached"] = json!(false);
    status["meters"]["codex"]["as_of"] = json!(at + Duration::seconds(1));
    assert_eq!(run_tick(&mut rt, &dir, &status, &svc)["launched"], 1);
    assert_eq!(run_tick(&mut rt, &dir, &status, &svc)["launched"], 0);
    status["meters"]["codex"]["as_of"] = json!(at + Duration::seconds(2));
    let recovered = run_tick(&mut rt, &dir, &status, &svc);
    assert_eq!(recovered["launched"], 1, "{recovered}");
    assert_eq!(runner.recorded_runs().len(), 2);
}

#[test]
fn slot_refill_refusal_recovers_while_web_prompt_is_active() {
    let (dir, svc, runner, mut rt) = setup_env(
        4,
        json!([{"project_id":"orbis","refill_mode":"always"}]),
    );
    for i in 0..4 {
        queue_item(&dir, "orbis", i);
    }
    let tick_with_prompt = |rt: &mut SlotRefillRuntime, status: &Value| -> Value {
        tick(rt, &status.clone().into(), Some(epoch_now()), || Some(1), Some(&svc), || Some(40.0)).unwrap();
        let doc: Value = serde_json::from_slice(&fs::read(dir.join(OUTPUT_FILE)).unwrap()).unwrap();
        doc["summary"].clone()
    };
    let at = Utc::now() - Duration::seconds(10);
    let mut status = json!({
        "provider_pacing_modes":{"codex":"normal"},
        "meters":{"codex":meter_at_weekly_pct(at, 15., 4, "weekly")}
    });
    status["meters"]["codex"]["limit_reached"] = json!("rate_limit_reached");
    assert_eq!(tick_with_prompt(&mut rt, &status)["launched"], 0);
    status["meters"]["codex"]["limit_reached"] = json!(false);
    status["meters"]["codex"]["as_of"] = json!(at + Duration::seconds(1));
    assert_eq!(tick_with_prompt(&mut rt, &status)["launched"], 1);
    assert_eq!(tick_with_prompt(&mut rt, &status)["launched"], 0);
    status["meters"]["codex"]["as_of"] = json!(at + Duration::seconds(2));
    let recovered = tick_with_prompt(&mut rt, &status);
    assert_eq!(recovered["launched"], 1, "{recovered}");
    assert_eq!(runner.recorded_runs().len(), 2);
}

#[test]
fn slot_refill_settled_peer_after_burn_clears_dirty_and_recovers_after_refusal() {
    let (dir, svc, runner, mut rt) = setup_env(
        4,
        json!([{"project_id":"orbis","refill_mode":"always"}]),
    );
    for i in 0..4 {
        queue_item(&dir, "orbis", i);
    }
    // Peer tracked during burn, then burn ends before the peer settles.
    enable_burn(&dir);
    rt.peers.track("settled", "linked", "parent", "openai");
    ToggleStore::new(&dir).apply_patch(&serde_json::from_value(json!({
        "provider_pacing":{"codex":{"pre_reset_burn_window_mins":0}},
        "burn_mode":{"codex":false}
    })).unwrap(), 125).unwrap();
    let at = Utc::now() - Duration::seconds(10);
    let mut status = json!({
        "provider_pacing_modes":{"codex":"normal"},
        "meters":{"codex":meter_at_weekly_pct(at, 15., 4, "weekly")}
    });
    status["meters"]["codex"]["limit_reached"] = json!("rate_limit_reached");
    assert_eq!(run_tick(&mut rt, &dir, &status, &svc)["launched"], 0);
    assert_eq!(rt.peers.len(), 0);
    assert!(rt.peers.dirty("codex"));
    // Pre-settlement healthy sample keeps dirty set, but permits one bounded probe.
    status["meters"]["codex"]["limit_reached"] = json!(false);
    status["meters"]["codex"]["as_of"] = json!(at + Duration::seconds(1));
    assert_eq!(run_tick(&mut rt, &dir, &status, &svc)["launched"], 1);
    assert!(rt.peers.dirty("codex"));
    // A second pre-settlement sample cannot exceed the single bounded probe.
    status["meters"]["codex"]["as_of"] = json!(at + Duration::seconds(2));
    assert_eq!(run_tick(&mut rt, &dir, &status, &svc)["launched"], 0);
    assert!(rt.peers.dirty("codex"));
    // Post-settlement healthy sample clears dirty outside burn and advances recovery.
    std::thread::sleep(std::time::Duration::from_millis(5));
    status["meters"]["codex"]["as_of"] = json!(Utc::now());
    let recovered = run_tick(&mut rt, &dir, &status, &svc);
    assert!(!rt.peers.dirty("codex"));
    assert_eq!(recovered["launched"], 1, "{recovered}");
    assert_eq!(runner.recorded_runs().len(), 2);
}
