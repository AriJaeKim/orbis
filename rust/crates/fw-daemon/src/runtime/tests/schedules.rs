use super::*;

#[test]
fn options_load_schedules_switch_only_with_the_http_api() {
    use crate::schedules::{DEFAULT_SCHEDULE_TICK_SECS, MIN_SCHEDULE_TICK_SECS};
    let skill = temp_root("fw-options-schedules");
    let daemon = skill.join("daemon");
    fs::create_dir(&daemon).unwrap();
    let load = |config: Value| {
        fs::write(skill.join(CONFIG_FILE), config.to_string()).unwrap();
        Options::for_daemon_dir(&daemon).map(|options| options.schedules)
    };
    let off = ScheduleConfig::default();
    assert!(!off.enabled);

    // Without the HTTP API the section is not read at all, not even to reject it.
    for section in [
        json!({"enabled": true}),
        json!({"enabled": true, "tick_interval_secs": "soon"}),
    ] {
        let config = json!({"daemon_http": {"enabled": false}, "daemon_schedules": section});
        assert_eq!(load(config).unwrap(), off);
    }
    // With the HTTP API on, schedules still need their own switch.
    for config in [
        json!({"daemon_http": {"enabled": true}}),
        json!({"daemon_http": {"enabled": true}, "daemon_schedules": {"enabled": false}}),
    ] {
        assert_eq!(load(config).unwrap(), off);
    }
    let on = |section: Value| {
        load(json!({"daemon_http": {"enabled": true}, "daemon_schedules": section}))
    };
    assert_eq!(
        on(json!({"enabled": true})).unwrap(),
        ScheduleConfig {
            enabled: true,
            tick_interval: Duration::from_secs(DEFAULT_SCHEDULE_TICK_SECS),
        }
    );
    assert_eq!(
        on(json!({"enabled": true, "tick_interval_secs": MIN_SCHEDULE_TICK_SECS})).unwrap(),
        ScheduleConfig {
            enabled: true,
            tick_interval: Duration::from_secs(MIN_SCHEDULE_TICK_SECS),
        }
    );
    // Enabled with a bad interval fails closed instead of guessing one.
    assert!(on(json!({"enabled": true, "tick_interval_secs": 0})).is_err());
    let _ = fs::remove_dir_all(&skill);
}

#[test]
fn options_load_schedule_resource_limits_with_safe_clamps() {
    use crate::schedules::{DEFAULT_MAX_RAM_PERCENT, ScheduleResourceLimits};
    let skill = temp_root("fw-options-schedule-limits");
    let daemon = skill.join("daemon");
    fs::create_dir(&daemon).unwrap();
    let load = |section: Value| {
        let config = json!({"daemon_http": {"enabled": true}, "daemon_schedules": section});
        fs::write(skill.join(CONFIG_FILE), config.to_string()).unwrap();
        Options::for_daemon_dir(&daemon).unwrap().schedule_limits
    };
    // Omitted: the daemon runs one cadence dispatch per tick under an 85% RAM ceiling.
    let default = load(json!({"enabled": true}));
    assert_eq!(default, ScheduleResourceLimits::daemon_default());
    assert_eq!(default.max_dispatches_per_tick, Some(1));
    assert_eq!(default.max_ram_percent, DEFAULT_MAX_RAM_PERCENT);

    let tuned =
        load(json!({"enabled": true, "max_dispatches_per_tick": 3, "max_ram_percent": 72.5}));
    assert_eq!(tuned.max_dispatches_per_tick, Some(3));
    assert_eq!(tuned.max_ram_percent, 72.5);

    // Clamped, never rejected, so a typo cannot stop the scheduler or lift the cap.
    let high =
        load(json!({"enabled": true, "max_dispatches_per_tick": 99, "max_ram_percent": 500}));
    assert_eq!(
        (high.max_dispatches_per_tick, high.max_ram_percent),
        (Some(4), 100.0)
    );
    let low = load(json!({"enabled": true, "max_dispatches_per_tick": 0, "max_ram_percent": -3}));
    assert_eq!(
        (low.max_dispatches_per_tick, low.max_ram_percent),
        (Some(1), 10.0)
    );
    let junk =
        load(json!({"enabled": true, "max_dispatches_per_tick": "all", "max_ram_percent": "high"}));
    assert_eq!(junk, ScheduleResourceLimits::daemon_default());
    let _ = fs::remove_dir_all(&skill);
}

#[test]
fn live_daemon_serves_schedules_and_dispatches_runs_only_when_enabled() {
    use crate::schedules::{
        MAX_SCHEDULE_TICK_SECS, SCHEDULE_OUTCOME_RECORDED, SCHEDULES_FILE_NAME, ScheduleStore,
    };
    const HOUR_SECS: u64 = 3600;
    const CORRUPT_STORE: &[u8] = b"{not json";
    let hourly = json!({
        "name": "Hourly sweep",
        "prompt": "sweep the queue",
        "cadence": {"kind": "interval", "interval_secs": HOUR_SECS},
    })
    .to_string();
    let live_options = |schedules: ScheduleConfig| Options {
        http: HttpConfig {
            enabled: true,
            port: 0,
        },
        providers: json!({}),
        schedules,
        ..Options::default()
    };
    // The tick is far longer than the test, so a dispatched run proves that
    // run-now wakes the scheduler thread instead of waiting for the next tick.
    let enabled = ScheduleConfig {
        enabled: true,
        tick_interval: Duration::from_secs(MAX_SCHEDULE_TICK_SECS),
    };
    let all_closed = |port: u16, token: &str, code: &str| {
        for (method, body) in [("GET", ""), ("POST", hourly.as_str())] {
            let (status, reply) = http_exchange(port, method, "/v1/schedules", Some(token), body);
            assert_eq!(status, 503, "{reply}");
            assert_eq!(reply["error"]["code"], code);
        }
    };

    // Off (the default): the routes stay closed and no store file appears.
    let dir = temp_root("fw-live-schedules-off");
    with_live_daemon(
        &dir,
        live_options(ScheduleConfig::default()),
        |port, token| {
            let (status, _) = http_exchange(port, "GET", "/v1/schedules", None, "");
            assert_eq!(status, 401);
            all_closed(port, token, "endpoint_unavailable");
        },
    );
    assert!(!dir.join(SCHEDULES_FILE_NAME).exists());
    let _ = fs::remove_dir_all(&dir);

    // On: create, run now, and the scheduler thread records the outcome.
    let dir = temp_root("fw-live-schedules-on");
    with_live_daemon(&dir, live_options(enabled), |port, token| {
        let (status, _) = http_exchange(port, "POST", "/v1/schedules", None, &hourly);
        assert_eq!(status, 401);
        let (status, created) = http_exchange(port, "POST", "/v1/schedules", Some(token), &hourly);
        assert_eq!(status, 201, "{created}");
        let id = created["schedule"]["id"].as_str().unwrap();
        let run = format!("/v1/schedules/{id}/run");
        let (status, ran) = http_exchange(port, "POST", &run, Some(token), "");
        assert_eq!(status, 202, "{ran}");
        assert_eq!(ran["queued"], true);
        let deadline = Instant::now() + LIVE_DAEMON_DEADLINE;
        loop {
            let (status, listed) = http_exchange(port, "GET", "/v1/schedules", Some(token), "");
            assert_eq!(status, 200, "{listed}");
            let row = &listed["schedules"][0];
            if row["last_outcome"] == SCHEDULE_OUTCOME_RECORDED {
                assert_eq!(row["run_count"], 1);
                assert_eq!(
                    listed["counts"],
                    json!({"total": 1, "active": 1, "paused": 0, "completed": 0})
                );
                // No prompt executor is wired here: the run was only recorded, so the
                // active schedule must not be presented as one that executes.
                assert_eq!(listed["scheduler"]["mode"], "record_only");
                assert_eq!(listed["scheduler"]["executes"], false);
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the manual run was never dispatched: {listed}"
            );
            thread::sleep(LIVE_DAEMON_POLL);
        }
    });
    // The run and its outcome survive the shutdown in `schedules.json`.
    let stored = ScheduleStore::open(dir.join(SCHEDULES_FILE_NAME))
        .unwrap()
        .list()
        .unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].run_count, 1);
    assert_eq!(
        stored[0].last_outcome.as_deref(),
        Some(SCHEDULE_OUTCOME_RECORDED)
    );
    let _ = fs::remove_dir_all(&dir);

    // A corrupt store keeps the routes closed and is left exactly as it was.
    let dir = temp_root("fw-live-schedules-corrupt");
    fs::write(dir.join(SCHEDULES_FILE_NAME), CORRUPT_STORE).unwrap();
    with_live_daemon(&dir, live_options(enabled), |port, token| {
        all_closed(port, token, "schedules_store_unavailable");
    });
    assert_eq!(
        fs::read(dir.join(SCHEDULES_FILE_NAME)).unwrap(),
        CORRUPT_STORE
    );
    let _ = fs::remove_dir_all(&dir);
}
