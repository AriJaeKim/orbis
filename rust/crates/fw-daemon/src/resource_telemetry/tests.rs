use super::*;
use crate::analytics_sqlite::{
    AnalyticsStore, AnalyticsWorker, GroupBy, ScorecardQuery, day_range_to_utc_ms,
};
use crate::host::{CpuProbeOutcome, CpuReading, disk_snapshot_from_bytes};
use crate::storage::tests::TempDir;
use fw_meters::resource_monitor::ProcessIdentity;
use std::sync::{Barrier, atomic::Ordering};

const STEP_MS: u64 = 5_000;

fn sample_with_cpu(bytes: u64, cpu_percent: f32) -> ProcessSample {
    ProcessSample {
        identity: ProcessIdentity {
            pid: 9,
            start_time_ms: 1_000,
        },
        cpu_percent,
        resident_bytes: bytes,
    }
}

fn sample(bytes: u64) -> ProcessSample {
    sample_with_cpu(bytes, 12.5)
}

fn expected_row(tick: u64) -> Value {
    json!({
        "sampled_at_ms": tick * STEP_MS,
        "pid": 9,
        "start_time_ms": 1_000,
        "cpu_percent": 12.5,
        "resident_bytes": tick,
    })
}

fn encodes(telemetry: &ResourceTelemetry) -> usize {
    telemetry.published.materializations.load(Ordering::Relaxed)
}

#[test]
fn idle_and_latest_only_hours_never_encode_history() {
    assert_eq!(SAMPLE_INTERVAL, Duration::from_millis(STEP_MS));
    for read_latest in [false, true] {
        let telemetry = ResourceTelemetry::with_host_sample_for_test(42.0, None);
        for tick in 1..=720 {
            let now = tick * STEP_MS;
            telemetry.published.tick(now, Some(sample(tick)));
            if read_latest {
                let reading = latest(Some(&telemetry), now + 17);
                assert_eq!(reading["schema_version"], SCHEMA_VERSION);
                assert_eq!(reading["sample"], expected_row(tick));
                assert_eq!(reading["age_ms"], 17);
                assert_eq!(reading["wave_inhibit"], false);
                assert_eq!(reading["sensors"]["ram"]["state"], "fresh");
                assert_eq!(reading["sensors"]["ram"]["value"], 42.0);
                assert_eq!(reading["sensors"]["cpu"]["state"], "unknown");
                assert!(reading["sensors"]["cpu"]["value"].is_null());
                assert_eq!(reading["process_cpu"]["state"], "fresh");
                assert_eq!(reading["process_cpu"]["value"], 12.5);
                assert_eq!(reading["process_cpu"]["age_ms"], 17);
            }
        }
        telemetry.published.tick(721 * STEP_MS, None);
        assert_eq!(encodes(&telemetry), 0);
        let history = telemetry.published.history.lock().unwrap();
        assert_eq!(history.generation, 721);
        assert_eq!(
            history
                .ring
                .window(history.now_ms, HISTORY_RETENTION_MS)
                .count(),
            720
        );
        // Latest must be independent of both history and the encoder.
        let _cache = telemetry.published.encoded.lock().unwrap();
        assert_eq!(latest(Some(&telemetry), history.now_ms)["age_ms"], STEP_MS);
    }
}

fn concurrent_history(telemetry: &ResourceTelemetry) -> Arc<Value> {
    let barrier = Barrier::new(16);
    thread::scope(|scope| {
        let readers: Vec<_> = (0..16)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    let samples = telemetry.published.samples();
                    let snap = telemetry.snapshot();
                    (samples, snap)
                })
            })
            .collect();
        let mut pairs = readers.into_iter().map(|reader| reader.join().unwrap());
        let (first_samples, first_snap) = pairs.next().unwrap();
        for (other_samples, other_snap) in pairs {
            assert!(Arc::ptr_eq(&first_samples, &other_samples));
            assert_eq!(first_snap["samples"], other_snap["samples"]);
        }
        first_snap
    })
}

#[test]
fn full_readers_share_one_ordered_result_per_requested_generation() {
    let telemetry = ResourceTelemetry::with_host_sample_for_test(42.0, None);
    for tick in 1..=720 {
        telemetry.published.tick(tick * STEP_MS, Some(sample(tick)));
    }
    let first = concurrent_history(&telemetry);
    assert_eq!(first["schema_version"], SCHEMA_VERSION);
    assert_eq!(
        first["samples"],
        Value::Array((1..=720).map(expected_row).collect())
    );
    assert_eq!(first["wave_inhibit"], false);
    assert_eq!(first["sensors"]["ram"]["state"], "fresh");
    assert_eq!(first["sensors"]["ram"]["value"], 42.0);
    assert_eq!(first["sensors"]["cpu"]["state"], "unknown");
    assert!(first["sensors"]["cpu"]["value"].is_null());
    assert_eq!(encodes(&telemetry), 1);
    telemetry.published.tick(721 * STEP_MS, Some(sample(721)));
    let boundary = concurrent_history(&telemetry);
    assert_eq!(boundary["samples"].as_array().unwrap().len(), 721);
    assert_eq!(boundary["samples"][0], expected_row(1));
    assert_eq!(boundary["samples"][720], expected_row(721));
    assert_eq!(encodes(&telemetry), 2);
    telemetry.published.tick(722 * STEP_MS, None);
    let next = concurrent_history(&telemetry);
    assert_eq!(next["schema_version"], SCHEMA_VERSION);
    assert_eq!(
        next["samples"],
        Value::Array((2..=721).map(expected_row).collect())
    );
    assert_eq!(encodes(&telemetry), 3);
    assert_eq!(first["samples"][0], expected_row(1));
}

#[test]
fn tick_during_encoding_cannot_publish_stale_history() {
    let telemetry = ResourceTelemetry::with_host_sample_for_test(42.0, None);
    let publication = &telemetry.published;
    publication.tick(STEP_MS, Some(sample(1)));
    let samples = publication.samples_with(|rows| {
        if !rows.is_empty() {
            publication.tick(STEP_MS + HISTORY_RETENTION_MS + 1, None);
        }
        encode_samples(rows)
    });
    assert!(samples.is_empty());
    assert!(Arc::ptr_eq(&samples, &publication.samples()));
    assert_eq!(telemetry.snapshot()["samples"], json!([]));
    assert_eq!(encodes(&telemetry), 2);
}

#[test]
fn snapshot_refreshes_wave_inhibit_and_ttl_decay_without_new_process_tick() {
    let telemetry = ResourceTelemetry::with_host_sample_for_test(42.0, 25.0);
    telemetry.published.tick(STEP_MS, Some(sample(1)));

    let initial = telemetry.snapshot();
    assert_eq!(encodes(&telemetry), 1);
    assert_eq!(initial["wave_inhibit"], false);
    assert_eq!(initial["sensors"]["ram"]["state"], "fresh");
    assert_eq!(initial["sensors"]["cpu"]["state"], "fresh");

    // Toggling wave_inhibit takes effect immediately without re-encoding samples.
    let guard = telemetry.inhibit_wave();
    let inhibited = telemetry.snapshot();
    assert_eq!(encodes(&telemetry), 1);
    assert_eq!(inhibited["wave_inhibit"], true);
    assert_eq!(inhibited["samples"], initial["samples"]);
    drop(guard);
    assert_eq!(telemetry.snapshot()["wave_inhibit"], false);
    assert_eq!(encodes(&telemetry), 1);

    // Aging host probes transitions Fresh -> Stale -> Unknown with no new process tick.
    let stale_at = Instant::now() - Duration::from_secs(CPU_RAM_TTL_SECS + 2);
    telemetry.sample_at_for_test(Some(42.0), Some(25.0), stale_at);
    let stale_snap = telemetry.snapshot();
    assert_eq!(encodes(&telemetry), 1);
    assert_eq!(stale_snap["sensors"]["ram"]["state"], "stale");
    assert_eq!(stale_snap["sensors"]["ram"]["value"], 42.0);

    let expired_at =
        Instant::now() - Duration::from_secs(CPU_RAM_TTL_SECS * STALE_WINDOW_MULTIPLIER + 1);
    telemetry.sample_at_for_test(Some(42.0), Some(25.0), expired_at);
    let unknown_snap = telemetry.snapshot();
    assert_eq!(encodes(&telemetry), 1);
    assert_eq!(unknown_snap["sensors"]["ram"]["state"], "unknown");
    assert!(unknown_snap["sensors"]["ram"]["value"].is_null());
}

#[test]
fn wave_inhibit_guard_refcounts_expires_on_ttl_and_releases_on_panic() {
    let telemetry = ResourceTelemetry::with_host_sample_for_test(40.0, 20.0);
    assert!(!telemetry.pressure.wave_inhibit());

    let outer = telemetry.inhibit_wave();
    assert!(telemetry.pressure.wave_inhibit());
    // External gate_queue idle poll must not clear an active RAII lease.
    telemetry.set_wave_inhibit(false);
    assert!(telemetry.pressure.wave_inhibit());
    drop(outer);
    assert!(!telemetry.pressure.wave_inhibit());

    // Panic unwind inside a wave runner always drops WaveInhibitGuard and releases wave_inhibit.
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = telemetry.inhibit_wave();
        assert!(telemetry.pressure.wave_inhibit());
        panic!("simulated wave runner failure");
    }));
    assert!(panicked.is_err());
    assert!(!telemetry.pressure.wave_inhibit());
    assert_eq!(telemetry.snapshot()["wave_inhibit"], false);

    // Bounded TTL safety releases leaked leases and stale external flags.
    let t0 = Instant::now();
    let _leaked = telemetry.pressure.inhibit_wave_for(t0, Duration::from_secs(10));
    telemetry
        .pressure
        .set_wave_inhibit_at(true, t0, Duration::from_secs(5));
    assert!(telemetry.pressure.wave_inhibit_at(t0 + Duration::from_secs(9)));
    assert!(!telemetry.pressure.wave_inhibit_at(t0 + Duration::from_secs(10)));
}

#[test]
fn latest_accepts_multicore_process_cpu_over_100_percent() {
    let telemetry = ResourceTelemetry::with_host_sample_for_test(42.0, 35.0);
    telemetry
        .published
        .tick(STEP_MS, Some(sample_with_cpu(1024, 150.0)));
    let reading = latest(Some(&telemetry), STEP_MS + 250);
    assert_eq!(reading["process_cpu"]["state"], "fresh");
    assert_eq!(reading["process_cpu"]["value"], 150.0);
    assert_eq!(reading["process_cpu"]["age_ms"], 250);

    telemetry
        .published
        .tick(2 * STEP_MS, Some(sample_with_cpu(1024, -1.0)));
    let neg = latest(Some(&telemetry), 2 * STEP_MS + 10);
    assert_eq!(neg["process_cpu"]["state"], "uncertain");
    assert!(neg["process_cpu"]["value"].is_null());

    telemetry
        .published
        .tick(3 * STEP_MS, Some(sample_with_cpu(1024, f32::NAN)));
    let nan = latest(Some(&telemetry), 3 * STEP_MS + 10);
    assert_eq!(nan["process_cpu"]["state"], "uncertain");
    assert!(nan["process_cpu"]["value"].is_null());
}

#[test]
fn real_probes_populate_disk_preserve_cpu_observed_ms_and_reach_stale_and_uncertain() {
    let (stop, _) = mpsc::channel();
    let telemetry = ResourceTelemetry {
        published: Arc::default(),
        pressure: Pressure::default(),
        stop,
        worker: None,
    };
    let t0 = Instant::now();
    let disk = disk_snapshot_from_bytes(1_000, 350).unwrap();
    let cpu0 = CpuReading {
        pct: 28.0,
        sampled_at: t0,
        observed_at_ms: 10_000,
    };
    telemetry.pressure.record_probes(
        t0,
        10_000,
        ProbeReading::Sample(54.0),
        CpuProbeOutcome::Sample(cpu0),
        ProbeReading::Sample(disk.used_pct),
    );
    let env0 = telemetry.sensor_envelopes_at(t0);
    assert_eq!(env0.disk.state, SensorState::Fresh);
    assert_eq!(env0.disk.value, Some(65.0));
    assert_eq!(env0.cpu.observed_at_ms, Some(10_000));

    // Cached CPU read 6s later must keep original observed_at_ms (10_000) matching age_ms (6_000).
    let t1 = t0 + Duration::from_secs(6);
    telemetry.pressure.record_probes(
        t1,
        16_000,
        ProbeReading::Sample(55.0),
        CpuProbeOutcome::Sample(cpu0),
        ProbeReading::Sample(disk.used_pct),
    );
    let env1 = telemetry.sensor_envelopes_at(t1);
    assert_eq!(env1.cpu.state, SensorState::Fresh);
    assert_eq!(env1.cpu.observed_at_ms, Some(10_000));
    assert_eq!(env1.cpu.age_ms, Some(6_000));
    assert_eq!(env1.ram.observed_at_ms, Some(16_000));

    // Stalled CPU past 15s preserves last-good reading as Stale while expiring admission load.
    let t2 = t0 + Duration::from_secs(20);
    telemetry.pressure.record_probes(
        t2,
        30_000,
        ProbeReading::Sample(56.0),
        CpuProbeOutcome::Stalled,
        ProbeReading::Sample(disk.used_pct),
    );
    let env2 = telemetry.sensor_envelopes_at(t2);
    assert_eq!(env2.cpu.state, SensorState::Stale);
    assert_eq!(env2.cpu.value, Some(28.0));
    assert_eq!(env2.cpu.observed_at_ms, Some(10_000));
    assert_eq!(env2.cpu.age_ms, Some(20_000));
    assert_eq!(telemetry.host_load_at(t2), (Some(56.0), None));

    // Probe failures preserve last-good timestamps, surface Uncertain, and block admission load.
    let t3 = t0 + Duration::from_secs(25);
    telemetry.pressure.record_probes(
        t3,
        35_000,
        ProbeReading::Failed,
        CpuProbeOutcome::Error,
        ProbeReading::Failed,
    );
    let env3 = telemetry.sensor_envelopes_at(t3);
    assert_eq!(env3.ram.state, SensorState::Uncertain);
    assert_eq!(env3.ram.value, None);
    assert_eq!(env3.ram.observed_at_ms, Some(30_000));
    assert_eq!(env3.cpu.state, SensorState::Uncertain);
    assert_eq!(env3.cpu.value, None);
    assert_eq!(env3.cpu.observed_at_ms, Some(10_000));
    assert_eq!(env3.disk.state, SensorState::Uncertain);
    assert_eq!(env3.disk.value, None);
    assert_eq!(env3.disk.observed_at_ms, Some(30_000));
    assert_eq!(telemetry.host_load_at(t3), (None, None));
}

#[test]
fn latest_matches_failed_ticks_clock_rollback_and_inclusive_expiry() {
    let telemetry = ResourceTelemetry::with_host_sample_for_test(42.0, None);
    let missing = json!({
        "schema_version": SCHEMA_VERSION,
        "sample": null,
        "age_ms": null,
        "wave_inhibit": false,
        "sensors": HostSensorEnvelopes::unknown(),
        "process_cpu": SensorEnvelope::<f64>::unknown(PROCESS_TTL_SECS),
    });
    assert_eq!(latest(None, 20), missing);
    telemetry.published.tick(20, None);
    let no_sample = latest(Some(&telemetry), 20);
    assert!(no_sample["sample"].is_null());
    assert!(no_sample["age_ms"].is_null());
    assert_eq!(no_sample["process_cpu"]["state"], "unknown");
    assert!(no_sample["process_cpu"]["value"].is_null());
    assert_eq!(telemetry.snapshot()["samples"], json!([]));
    telemetry.published.tick(STEP_MS, Some(sample(1)));
    telemetry.published.tick(2 * STEP_MS, Some(sample(2)));
    assert_eq!(latest(Some(&telemetry), 1)["age_ms"], 0);
    telemetry.published.tick(STEP_MS + 1, None);
    assert_eq!(
        latest(Some(&telemetry), STEP_MS + 1)["sample"],
        expected_row(1)
    );
    assert_eq!(telemetry.snapshot()["samples"], json!([expected_row(1)]));
    let end = 2 * STEP_MS + HISTORY_RETENTION_MS;
    telemetry.published.tick(end, None);
    let expired_proc = latest(Some(&telemetry), end);
    assert_eq!(expired_proc["schema_version"], SCHEMA_VERSION);
    assert_eq!(expired_proc["sample"], expected_row(2));
    assert_eq!(expired_proc["age_ms"], HISTORY_RETENTION_MS);
    assert_eq!(expired_proc["process_cpu"]["state"], "unknown");
    assert!(expired_proc["process_cpu"]["value"].is_null());
    assert_eq!(telemetry.snapshot()["samples"], json!([expected_row(2)]));
    telemetry.published.tick(end + 1, None);
    let after_end = latest(Some(&telemetry), end + 1);
    assert!(after_end["sample"].is_null());
    assert!(after_end["age_ms"].is_null());
    assert_eq!(telemetry.snapshot()["samples"], json!([]));
}

#[test]
fn memory_alert_suppresses_critical_push_during_wave_inhibit() {
    use crate::host::MemoryPressure;
    use crate::push_notify::PushSender;
    let state = TempDir::new("fw-wave-inhibit-alert");
    let sender = Arc::new(PushSender::loopback(
        state.path(),
        fw_contract::environment::RuntimeEnvironment::Staging,
    ));
    let weak = Arc::downgrade(&sender);
    let mut alert = MemoryAlert::default();
    let t0 = Instant::now();
    alert.observe_with_inhibit(MemoryPressure::Critical, t0, true, &weak);
    assert!(!alert.latched);
    assert_eq!(alert.last_alert, None);
    alert.observe_with_inhibit(
        MemoryPressure::Critical,
        t0 + Duration::from_secs(1),
        false,
        &weak,
    );
    assert!(alert.latched);
    assert_eq!(alert.last_alert, Some(t0 + Duration::from_secs(1)));
    alert.observe_with_inhibit(MemoryPressure::Normal, t0 + Duration::from_secs(2), true, &weak);
    assert!(!alert.latched);
}

#[test]
fn snapshot_envelopes_expose_uncertain_on_invalid_probe_and_no_zero_fallback() {
    let telemetry = ResourceTelemetry::with_host_sample_for_test(f64::NAN, Some(f64::INFINITY));
    telemetry.set_wave_inhibit(true);
    let env = telemetry.sensor_envelopes_at(Instant::now());
    assert_eq!(env.ram.state, SensorState::Uncertain);
    assert_eq!(env.ram.value, None);
    assert_eq!(env.cpu.state, SensorState::Uncertain);
    assert_eq!(env.cpu.value, None);
    assert_eq!(env.disk.state, SensorState::Unknown);
    assert_eq!(env.disk.value, None);
    assert_eq!(env.gpu.state, SensorState::Unknown);
    assert_eq!(env.gpu.value, None);
    assert!(env.wave_inhibit);
    let snap = telemetry.snapshot();
    assert_eq!(snap["wave_inhibit"], true);
    assert_eq!(snap["sensors"]["ram"]["state"], "uncertain");
    assert!(snap["sensors"]["ram"]["value"].is_null());
    assert_eq!(snap["sensors"]["disk"]["state"], "unknown");
    assert!(snap["sensors"]["disk"]["value"].is_null());
    assert_eq!(snap["sensors"]["cpu"]["ttl_ms"], CPU_RAM_TTL_SECS * 1_000);
}

#[test]
fn host_sample_emission_persists_fairness_and_fails_open() {
    let state = TempDir::new("fw-res-telemetry-analytics");
    let worker = AnalyticsWorker::spawn(state.path().to_path_buf());
    let ts_ms = day_range_to_utc_ms(20261225, 20261225).unwrap().0 + 60_000;
    let tx = worker.emitter();
    ResourceTelemetry::emit_host_sample_if_ready(
        Some(&tx),
        "node_1",
        100,
        Some(42.0),
        Some(38.0),
        ts_ms,
    );
    ResourceTelemetry::emit_host_sample_if_ready(
        Some(&tx),
        "node_2",
        100,
        Some(42.0),
        Some(38.0),
        ts_ms,
    );
    ResourceTelemetry::emit_host_sample_if_ready(Some(&tx), "cpu_only", 100, None, Some(55.0), ts_ms);
    ResourceTelemetry::emit_host_sample_if_ready(Some(&tx), "ram_only", 100, Some(55.0), None, ts_ms);
    ResourceTelemetry::emit_host_sample_if_ready(Some(&tx), "node_1", 100, None, None, ts_ms);
    let dead = AnalyticsEmitter::disconnected_for_test();
    ResourceTelemetry::emit_host_sample_if_ready(
        Some(&dead),
        "node_1",
        100,
        Some(92.0),
        Some(95.0),
        ts_ms,
    );
    tx.flush_for_test();

    let sc = AnalyticsStore::for_state_dir(state.path())
        .query_scorecard(&ScorecardQuery {
            window_label: "7d".into(),
            start_day: 20261220,
            end_day: 20261225,
            repo: None,
            group_by: GroupBy::None,
        })
        .unwrap();
    assert_eq!(sc.data_completeness.hosts_sampled, 2);
    assert_eq!(sc.kpis.guard_breach_asymmetry_pct, None);
    assert!((sc.kpis.load_balance_jain_index.unwrap() - 1.0).abs() < 1e-6);
}

#[test]
fn host_load_expires_cpu_independently_of_ram() {
    let (stop, _) = mpsc::channel();
    let telemetry = ResourceTelemetry {
        published: Arc::default(),
        pressure: Pressure::default(),
        stop,
        worker: None,
    };
    let t0 = Instant::now();
    telemetry.pressure.publish(HostLoad {
        ram_sampled_at: Some(t0 + Duration::from_secs(10)),
        ram_pct: Some(52.0),
        cpu_sampled_at: Some(t0),
        cpu_pct: Some(41.0),
        ..HostLoad::default()
    });
    assert_eq!(
        telemetry.host_load_at(t0 + Duration::from_secs(14)),
        (Some(52.0), Some(41.0))
    );
    assert_eq!(
        telemetry.host_load_at(t0 + Duration::from_secs(15)),
        (Some(52.0), None)
    );
    assert_eq!(
        telemetry.host_load_at(t0 + Duration::from_secs(25)),
        (None, None)
    );
    telemetry.pressure.publish(HostLoad {
        ram_sampled_at: Some(t0),
        ram_pct: Some(52.0),
        cpu_sampled_at: Some(t0 + Duration::from_secs(10)),
        cpu_pct: Some(41.0),
        ..HostLoad::default()
    });
    assert_eq!(
        telemetry.host_load_at(t0 + MAX_HOST_SAMPLE_AGE),
        (None, Some(41.0))
    );
}
