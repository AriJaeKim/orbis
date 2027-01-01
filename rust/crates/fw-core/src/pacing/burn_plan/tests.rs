
use super::*;
use chrono::Duration;
fn reading() -> Reading {
    let observed_at = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    Reading {
        observed_at,
        weekly: Window {
            used_pct: 25.0,
            reset_at: observed_at + Duration::hours(60),
            configured_cap: 90.0,
            reserved_pct: Some(6.0),
        },
        authorized_cap: 85.0,
        five_hour: ShortWindow::WeeklyOnly,
        burn_deadline_at: None,
    }
}
fn host() -> Host {
    Host {
        id: "local".into(),
        ram_pct: Some(85.0),
        cpu_pct: Some(90.0),
        cpu_limit_pct: 90.0,
        streams: 7,
        active_heavy: 0,
        max_heavy: 7,
    }
}
fn demand(hosts: &[Host], active: usize) -> Demand<'_> {
    Demand {
        active,
        tasks: &[
            Task::Heavy,
            Task::Heavy,
            Task::Heavy,
            Task::LocalLight,
            Task::LocalLight,
            Task::LocalLight,
            Task::LocalLight,
        ],
        stream_capacity: 7,
        hosts,
        worker_hours: Some(1.0),
    }
}

#[test]
fn pacing_budget_uses_live_reset_caps_reservations_and_optional_deadline() {
    let mut r = reading();
    let mut h = History::default();
    let run = |h: &mut History, r: Reading| h.plan(r.observed_at, r, demand(&[host()], 0));
    let p = run(&mut h, r);
    assert_eq!(p.required_burn_rate_pct_per_hr, Some(1.25));
    assert_eq!(p.allowed_rate_pct_per_hr, Some(0.9));
    assert_eq!(p.five_hour_rate_limit, None);
    assert_eq!((p.state, p.new_admissions), (State::Calibrating, 1));
    r.burn_deadline_at = Some(r.observed_at + Duration::hours(20));
    let p = run(&mut h, r);
    assert_eq!(p.allowed_rate_pct_per_hr, Some(2.7));
    assert_eq!(p.meter_reset_at, Some(r.weekly.reset_at));
    r.burn_deadline_at = Some(r.weekly.reset_at + Duration::hours(10));
    assert_eq!(run(&mut h, r).effective_reset_at, Some(r.weekly.reset_at));
    r.burn_deadline_at = Some(r.observed_at);
    assert_eq!(run(&mut h, r).state, State::Hold);
    r.burn_deadline_at = None;
    r.five_hour = ShortWindow::Active {
        window: Window {
            used_pct: 72.0,
            reserved_pct: Some(4.0),
            configured_cap: 81.0,
            reset_at: r.observed_at + Duration::hours(4),
        },
        reserve_pct: 20.0,
        k: Some(2.0),
    };
    let p = run(&mut History::default(), r);
    assert_eq!(p.five_hour_budget_pct, Some(4.0));
    assert_eq!(p.five_hour_rate_limit, Some(0.5));
    assert!(p.reason_codes.contains(&"five_hour_binding".into()));
    let json = serde_json::to_string(&p).unwrap();
    assert_eq!(serde_json::from_str::<BurnPlan>(&json).unwrap(), p);
}

#[test]
fn pacing_invalid_stale_expired_or_mismatched_readings_hold() {
    let mut r = reading();
    let mut history = History::default();
    let run = |h: &mut History, now, r| h.plan(now, r, demand(&[host()], 0));
    let now = r.observed_at;
    assert_eq!(
        run(&mut history, now + Duration::hours(2), r).state,
        State::Hold
    );
    assert_eq!(
        run(
            &mut history,
            now,
            Reading {
                five_hour: ShortWindow::Unknown,
                ..r
            }
        )
        .state,
        State::Hold
    );
    assert_eq!(run(&mut history, now, r).state, State::Calibrating);
    r.weekly.reset_at += Duration::hours(1);
    assert_eq!(run(&mut history, now, r).state, State::Hold);
    r.weekly.reset_at = now;
    assert_eq!(run(&mut history, now, r).state, State::Hold);
    r.weekly.used_pct = f64::NAN;
    assert_eq!(run(&mut history, now, r).state, State::Hold);
}

#[test]
fn pacing_hysteresis_counts_distinct_samples_and_uses_worker_hours() {
    let mut r = reading();
    let mut history = History::default();
    let run =
        |h: &mut History, r: Reading, active| h.plan(r.observed_at, r, demand(&[host()], active));
    assert_eq!(run(&mut history, r, 1).new_admissions, 0);
    r.observed_at += Duration::hours(1);
    r.weekly.used_pct += 0.25;
    for _ in 0..3 {
        let p = run(&mut history, r, 1);
        assert_eq!(p.state, State::Maintain);
        assert_eq!(p.observed_pct_per_worker_hr, Some(0.25));
        assert_eq!(p.target_concurrent_workers, 4);
    }
    r.observed_at += Duration::hours(1);
    r.weekly.used_pct += 0.25;
    let p = run(&mut history, r, 1);
    assert_eq!((p.state, p.new_admissions), (State::Burn, 1));
    assert_eq!(run(&mut history, r, 2).new_admissions, 0);
    for expected in [State::Maintain, State::StepDown] {
        r.observed_at += Duration::hours(1);
        r.weekly.used_pct += 2.0;
        let p = run(&mut history, r, 2);
        assert_eq!(p.state, expected);
        assert_eq!(
            p.next_concurrent_workers,
            if expected == State::StepDown { 1 } else { 2 }
        );
        assert_eq!(p.new_admissions, 0);
    }
}

#[test]
fn pacing_host_limits_leave_light_tasks_independent() {
    let r = reading();
    let mut h = host();
    h.active_heavy = 2;
    let plan = |h: Host| History::default().plan(r.observed_at, r, demand(&[h], 0));
    let p = plan(h.clone());
    assert_eq!((p.heavy_build_slots, p.light_swarm_slots), (0, 1));
    h.cpu_pct = Some(94.0);
    assert_eq!(plan(h.clone()).state, State::Hold);
    h.cpu_limit_pct = 95.0;
    assert_eq!(plan(h.clone()).new_admissions, 1);
    h.ram_pct = Some(86.0);
    assert_eq!(plan(h.clone()).new_admissions, 0);
    h.ram_pct = Some(91.0);
    assert!(plan(h).hosts[0].stop_heavy);
}

#[test]
fn pacing_mismatches_hold_until_a_newer_consistent_sample() {
    for reason in [
        "window_mismatch",
        "weekly_reset_mismatch",
        "five_hour_reset_mismatch",
        "weekly_usage_mismatch",
        "five_hour_usage_mismatch",
    ] {
        let mut r = reading();
        r.five_hour = ShortWindow::Active {
            window: Window {
                reset_at: r.observed_at + Duration::hours(4),
                ..r.weekly
            },
            reserve_pct: 0.,
            k: None,
        };
        let mut history = History::default();
        let run = |h: &mut History, r: Reading| h.plan(r.observed_at, r, demand(&[host()], 1));
        run(&mut history, r);
        r.observed_at += Duration::minutes(1);
        r.weekly.used_pct += 1.;
        let ShortWindow::Active { ref mut window, .. } = r.five_hour else {
            unreachable!()
        };
        window.used_pct += 2.;
        window.reset_at -= Duration::seconds(1);
        r.weekly.reset_at += Duration::seconds(2);
        assert_eq!(run(&mut history, r).observed_pct_per_worker_hr, Some(1.));
        let old = r;
        r.observed_at += Duration::minutes(1);
        let ShortWindow::Active { ref mut window, .. } = r.five_hour else {
            unreachable!()
        };
        match reason {
            "window_mismatch" => r.five_hour = ShortWindow::WeeklyOnly,
            "weekly_reset_mismatch" => r.weekly.reset_at += Duration::seconds(3),
            "five_hour_reset_mismatch" => window.reset_at += Duration::minutes(1),
            "weekly_usage_mismatch" => r.weekly.used_pct -= 1.,
            _ => window.used_pct -= 1.,
        }
        for _ in 0..2 {
            let held = run(&mut history, r);
            assert_eq!(held.state, State::Hold);
            assert_eq!(held.reason_codes, [reason]);
        }
        assert_eq!(run(&mut history, old).reason_codes, ["out_of_order"]);
        assert_eq!(history.observed_at(), Some(r.observed_at));
        assert_eq!(
            (history.worker_hours, history.paired_short, history.streak),
            (0., 0., 0)
        );
        r.observed_at += Duration::minutes(1);
        r.weekly.used_pct += 3.;
        assert_eq!(run(&mut history, r).observed_pct_per_worker_hr, Some(3.));
    }
}

#[test]
fn pacing_prioritizes_eligible_work_before_host_preference() {
    use Task::*;
    let r = reading();
    let hosts = [
        Host {
            id: "peer".into(),
            max_heavy: 0,
            ..host()
        },
        host(),
    ];
    let run = |tasks: &[Task]| {
        History::default().plan(
            r.observed_at,
            r,
            Demand {
                tasks,
                ..demand(&hosts, 0)
            },
        )
    };
    assert_eq!(
        run(&[LocalLight, PortableLight, Heavy]).hosts[1].light_swarm_slots,
        1
    );
    assert_eq!(run(&[Heavy, PortableLight]).hosts[1].heavy_build_slots, 1);
    assert_eq!(run(&[PortableLight, Heavy]).hosts[0].light_swarm_slots, 1);
}

#[test]
fn two_hosts_keep_independent_cpu_ram_and_heavy_limits() {
    let r = reading();
    assert_eq!(cpu_ceiling_pct_with_overrides("node-b.local", Some("node-b=90")), 90.0);
    assert_eq!(cpu_ceiling_pct_with_overrides("workstation-a", Some("node-b=90")), CPU_MAX_PCT);
    for (local, remote) in [("workstation-a", "node-b"), ("node-b", "workstation-a")] {
        // The daemon normalizes its own pool to "local". Only portable reads can leave it.
        let mut hosts = [host(), host()];
        hosts[0].active_heavy = 2;
        hosts[1].id = remote.into();
        let limit = if remote == "workstation-a" { 95. } else { 90. };
        hosts[1].cpu_limit_pct = if remote == "workstation-a" { 100. } else { 90. };
        hosts[1].cpu_pct = Some(limit);
        let plan = |hosts: &[Host], task| History::default().plan(r.observed_at, r, Demand {
            tasks: &[task], ..demand(hosts, 0)
        });
        assert_eq!(plan(&hosts, Task::Heavy).new_admissions, 0, "{local}");
        hosts[0].active_heavy = 1;
        assert_eq!(plan(&hosts, Task::Heavy).heavy_build_slots, 1);
        hosts[0].cpu_pct = Some(90.1);
        let p = plan(&hosts, Task::PortableLight);
        assert_eq!(p.new_admissions, 1);
        assert_eq!(p.hosts[1].host_id, remote);
        assert_eq!(p.hosts[1].light_swarm_slots, 1);
        for cpu in [91., 95.] {
            hosts[1].cpu_pct = Some(cpu);
            assert_eq!(plan(&hosts, Task::PortableLight).new_admissions,
                usize::from(remote == "workstation-a"), "{remote} at {cpu}");
        }
        hosts[1].cpu_pct = Some(limit + 0.1);
        assert_eq!(plan(&hosts, Task::PortableLight).state, State::Hold);
        hosts[1].cpu_pct = Some(30.);
        hosts[1].ram_pct = Some(85.1);
        assert_eq!(plan(&hosts, Task::PortableLight).new_admissions, 0);
        hosts[1].ram_pct = Some(30.);
        hosts[1].streams = 0;
        assert_eq!(plan(&hosts, Task::PortableLight).new_admissions, 0);
    }
}

#[test]
fn worker_ceiling_survives_higher_provider_and_operator_caps() {
    let mut r = reading();
    r.authorized_cap = 100.;
    r.weekly.reserved_pct = None;
    let plan = |r: Reading| History::default().plan(r.observed_at, r, demand(&[host()], 0));
    r.weekly.used_pct = 84.99;
    assert_eq!(plan(r).new_admissions, 1);
    r.weekly.used_pct = 85.;
    assert_eq!(plan(r).state, State::Hold);
    r.five_hour = ShortWindow::Active {
        window: Window { reset_at: r.observed_at + Duration::hours(2), ..r.weekly },
        reserve_pct: 0.,
        k: None,
    };
    r.weekly.used_pct = 5.;
    let p = plan(r);
    assert_eq!((p.state, p.new_admissions), (State::Hold, 0));
}

#[test]
fn pacing_four_hour_decay_weights_attributed_rates_and_conversion_together() {
    let mut r = reading();
    let mut history = History::default();
    let start = r.observed_at;
    let end = start + Duration::minutes(295);
    let mut sample = |minutes, weekly, short| {
        r.observed_at = start + Duration::minutes(minutes);
        r.weekly.used_pct = weekly;
        r.five_hour = ShortWindow::Active {
            window: Window { reset_at: end, used_pct: short, ..r.weekly },
            reserve_pct: 0.,
            k: None,
        };
        history.plan(r.observed_at, r, demand(&[host()], 1))
    };
    assert_eq!(sample(0, 10., 5.).observed_pct_per_worker_hr, None);
    assert_eq!(sample(10, 12., 9.).observed_pct_per_worker_hr, Some(2.));
    let p = sample(250, 16., 21.);
    assert_eq!(p.observed_pct_per_worker_hr, Some(5. / 1.5));
    // Weighted short/weekly ratio = (4/2 + 12) / (2/2 + 4).
    assert_eq!(p.five_hour_rate_limit, Some(58. / (2.8 * 0.75)));
    assert_eq!(sample(250, 16., 21.), p);
}

#[test]
fn pacing_velocity_integrates_small_errors_and_recovers_from_saturation() {
    let mut pi = Velocity::default();
    assert_eq!(pi.update(0.06, 1., true, true), 0);
    assert_eq!(pi.update(0.06, 1., true, true), 1);
    for _ in 0..50 {
        assert_eq!(pi.update(1., 1., true, true), 1);
    }
    assert_eq!(pi.update(-0.3, 0.1, true, true), -1);
    assert_eq!(pi.update(1., 1., false, true), 0);
    assert_eq!(pi.update(0.01, 0.01, true, true), 0);
}
