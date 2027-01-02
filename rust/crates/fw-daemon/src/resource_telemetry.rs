//! Sample the daemon process outside the HTTP request path.
#![forbid(unsafe_code)]

use crate::analytics_sqlite::{AnalyticsEmitter, AnalyticsEvent, HostSampleFact, try_emit_global};
use fw_http_proto::SCHEMA_VERSION;
use fw_meters::resource_monitor::{
    HISTORY_RETENTION_MS, History, ProcessSample, ProcessSampler, Snapshot,
};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex, PoisonError, RwLock, mpsc},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const SAMPLE_INTERVAL: Duration = Duration::from_secs(5);
const MAX_HOST_SAMPLE_AGE: Duration = crate::host::CPU_SAMPLE_MAX_AGE;
const RAM_GUARD_PCT: f64 = 85.0;
const CPU_GUARD_PCT: f64 = 90.0;

pub(crate) fn empty_history() -> Value {
    let sensors = HostSensorEnvelopes::unknown();
    json!({
        "schema_version": SCHEMA_VERSION,
        "samples": [],
        "wave_inhibit": false,
        "sensors": sensors,
    })
}

#[derive(Clone, Copy)]
struct Reading {
    sampled_at_ms: u64,
    process: ProcessSample,
}

impl Reading {
    fn from_snapshot(snapshot: &Snapshot) -> Self {
        Self {
            sampled_at_ms: snapshot.sampled_at_ms,
            process: snapshot.processes[0],
        }
    }

    fn into_json(self) -> Value {
        json!({
            "sampled_at_ms": self.sampled_at_ms,
            "pid": self.process.identity.pid,
            "start_time_ms": self.process.identity.start_time_ms,
            "cpu_percent": self.process.cpu_percent,
            "resident_bytes": self.process.resident_bytes,
        })
    }
}

#[derive(Default)]
struct ProcessHistory {
    ring: History,
    now_ms: u64,
    generation: u64,
}

#[derive(Default)]
struct Publication {
    history: Mutex<ProcessHistory>,
    latest: RwLock<Option<Reading>>,
    // Only full readers take this lock. Keep one result and reclaim it on
    // the next miss so the sampler never even drops a tree of JSON rows.
    encoded: Mutex<Option<(u64, Arc<Value>)>>,
    #[cfg(test)]
    materializations: std::sync::atomic::AtomicUsize,
}

impl Publication {
    fn tick(&self, now_ms: u64, sample: Option<ProcessSample>) {
        let mut history = self.history.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(process) = sample {
            history.ring.record(Snapshot {
                sampled_at_ms: now_ms,
                processes: Box::new([process]),
            });
        } else {
            history.ring.expire(now_ms);
        }
        history.now_ms = now_ms;
        history.generation += 1;
        *self.latest.write().unwrap_or_else(PoisonError::into_inner) =
            history.ring.latest_at(now_ms).map(Reading::from_snapshot);
    }

    fn snapshot_with(&self, encode: impl Fn(Vec<Reading>) -> Value) -> Arc<Value> {
        let mut cache = self.encoded.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            let (generation, rows) = {
                let history = self.history.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some((generation, value)) = &*cache
                    && *generation == history.generation
                {
                    return Arc::clone(value);
                }
                let rows: Vec<_> = history
                    .ring
                    .window(history.now_ms, HISTORY_RETENTION_MS)
                    .map(Reading::from_snapshot)
                    .collect();
                (history.generation, rows)
            };
            #[cfg(test)]
            self.materializations
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let value = Arc::new(encode(rows));
            // A tick can advance the window while JSON is being built.
            let history = self.history.lock().unwrap_or_else(PoisonError::into_inner);
            if generation == history.generation {
                let previous = cache.replace((generation, Arc::clone(&value)));
                drop(history);
                drop(previous);
                return value;
            }
        }
    }
}

pub(crate) fn latest(telemetry: Option<&ResourceTelemetry>, now_ms: u64) -> Value {
    let sample = telemetry.and_then(|t| {
        *t.published
            .latest
            .read()
            .unwrap_or_else(PoisonError::into_inner)
    });
    let age_ms = sample.map(|row| now_ms.saturating_sub(row.sampled_at_ms));
    let sensors = telemetry
        .map(|t| t.sensor_envelopes_at(Instant::now()))
        .unwrap_or_else(HostSensorEnvelopes::unknown);
    let process_cpu = SensorEnvelope::from_sample_at_ms(
        sample.map(|row| f64::from(row.process.cpu_percent)),
        sample.map(|row| row.sampled_at_ms),
        now_ms,
        PROCESS_TTL_SECS,
        false,
        |pct| fw_core::resource_scaling::valid_utilization_pct(*pct),
    );
    json!({
        "schema_version": SCHEMA_VERSION,
        "sample": sample.map(Reading::into_json),
        "age_ms": age_ms,
        "wave_inhibit": sensors.wave_inhibit,
        "sensors": sensors,
        "process_cpu": process_cpu,
    })
}

mod envelope;
pub(crate) use envelope::{HostSensorEnvelopes, PROCESS_TTL_SECS, SensorEnvelope};
#[cfg(test)]
pub(crate) use envelope::{CPU_RAM_TTL_SECS, SensorState};
mod pressure;
pub(crate) use pressure::{Background, Cadence, LiveTrim, Pressure};

pub const DEFAULT_MAX_NODE_RAM_PCT: f64 = 85.0;
pub const DEFAULT_MAX_NODE_CPU_PCT: f64 = 85.0;

#[derive(Default)]
struct HostLoad {
    ram_sampled_at: Option<std::time::Instant>,
    ram_observed_at_ms: Option<u64>,
    ram_pct: Option<f64>,
    ram_error: bool,
    cpu_sampled_at: Option<std::time::Instant>,
    cpu_observed_at_ms: Option<u64>,
    cpu_pct: Option<f64>,
    cpu_error: bool,
    disk_sampled_at: Option<std::time::Instant>,
    disk_observed_at_ms: Option<u64>,
    disk_pct: Option<f64>,
    disk_error: bool,
    gpu_sampled_at: Option<std::time::Instant>,
    gpu_observed_at_ms: Option<u64>,
    gpu_pct: Option<f64>,
    gpu_error: bool,
}

pub(crate) struct ResourceTelemetry {
    published: Arc<Publication>,
    pub(crate) pressure: Pressure,
    stop: mpsc::Sender<()>,
    worker: Option<JoinHandle<()>>,
}

const CRITICAL_ALERT_COOLDOWN: Duration = Duration::from_secs(15 * 60);

#[derive(Default)]
pub(crate) struct MemoryAlert {
    latched: bool,
    last_alert: Option<Instant>,
}

impl MemoryAlert {
    #[cfg(test)]
    pub(crate) fn observe(
        &mut self,
        pressure: crate::host::MemoryPressure,
        now: Instant,
        push: &std::sync::Weak<crate::push_notify::PushSender>,
    ) {
        self.observe_with_inhibit(pressure, now, false, push);
    }

    /// Suppresses transient critical push alerts while `wave_inhibit` is active without latching.
    pub(crate) fn observe_with_inhibit(
        &mut self,
        pressure: crate::host::MemoryPressure,
        now: Instant,
        wave_inhibit: bool,
        push: &std::sync::Weak<crate::push_notify::PushSender>,
    ) {
        use crate::host::MemoryPressure;
        // Normal is strictly below WARNING_USED_PERCENT. Warning never re-arms.
        if pressure == MemoryPressure::Normal {
            self.latched = false;
        }
        if wave_inhibit {
            return;
        }
        if pressure == MemoryPressure::Critical
            && !self.latched
            && self.last_alert.is_none_or(|last| now.duration_since(last) >= CRITICAL_ALERT_COOLDOWN)
            && let Some(sender) = push.upgrade()
        {
            sender.alert(crate::push_notify::Severity::Critical);
            self.latched = true;
            self.last_alert = Some(now);
        }
    }
}

impl ResourceTelemetry {
    pub(crate) fn spawn(push: std::sync::Weak<crate::push_notify::PushSender>) -> Self {
        Self::spawn_with_analytics(None, "local".to_owned(), 100, push)
    }

    pub(crate) fn spawn_with_analytics(
        analytics: Option<AnalyticsEmitter>,
        node_label: String,
        weight_bp: i64,
        push: std::sync::Weak<crate::push_notify::PushSender>,
    ) -> Self {
        let published = Arc::new(Publication::default());
        let (stop, receiver) = mpsc::channel();
        let output = Arc::clone(&published);
        let pressure = Pressure::default();
        let host_output = pressure.clone();
        let worker = thread::Builder::new()
            .name("fw-resource-telemetry".into())
            .spawn(move || {
                let mut sampler = None;
                let mut memory_alert = MemoryAlert::default();
                while matches!(receiver.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                    let now_i64 = chrono::Utc::now().timestamp_millis().max(0);
                    let now = now_i64 as u64;
                    let memory = crate::host::sample_memory();
                    if let Some(sample) = memory {
                        memory_alert.observe_with_inhibit(
                            sample.pressure,
                            Instant::now(),
                            host_output.wave_inhibit(),
                            &push,
                        );
                    }
                    let ram_pct = memory.map(|sample| sample.used_percent);
                    let ram_sampled_at = ram_pct.map(|_| std::time::Instant::now());
                    let ram_observed_at_ms = ram_pct.map(|_| now);
                    let cpu_reading = crate::host::sample_cpu_reading();
                    let (cpu_pct, cpu_sampled_at, cpu_observed_at_ms) = match cpu_reading {
                        Some((pct, at)) => (Some(pct), Some(at), Some(now)),
                        None => (None, None, None),
                    };
                    host_output.publish(HostLoad {
                        ram_sampled_at,
                        ram_observed_at_ms,
                        ram_pct,
                        cpu_sampled_at,
                        cpu_observed_at_ms,
                        cpu_pct,
                        ..HostLoad::default()
                    });
                    sampler = sampler.or_else(|| ProcessSampler::attach(std::process::id()));
                    let sample = sampler.as_mut().and_then(ProcessSampler::sample);
                    Self::emit_host_sample_if_ready(
                        analytics.as_ref(),
                        &node_label,
                        weight_bp,
                        ram_pct,
                        cpu_pct,
                        now_i64,
                    );
                    if sample.is_none() {
                        sampler = None;
                    }
                    output.tick(now, sample);
                    if !matches!(
                        receiver.recv_timeout(SAMPLE_INTERVAL),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    ) {
                        break;
                    }
                }
            })
            .ok();
        Self {
            published,
            pressure,
            stop,
            worker,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_host_sample_for_test(ram_pct: f64, cpu_pct: impl Into<Option<f64>>) -> Self {
        let (stop, _) = mpsc::channel();
        let telemetry = Self {
            published: Arc::default(),
            pressure: Pressure::default(),
            stop,
            worker: None,
        };
        telemetry.set_host_sample_for_test(ram_pct, cpu_pct);
        telemetry
    }

    #[cfg(test)]
    pub(crate) fn set_host_sample_for_test(&self, ram_pct: f64, cpu_pct: impl Into<Option<f64>>) {
        self.sample_at_for_test(Some(ram_pct), cpu_pct.into(), std::time::Instant::now());
    }

    #[cfg(test)]
    pub(crate) fn sample_at_for_test(
        &self, ram_pct: Option<f64>, cpu_pct: Option<f64>, now: std::time::Instant,
    ) {
        let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        self.pressure.publish(HostLoad {
            ram_sampled_at: ram_pct.map(|_| now),
            ram_observed_at_ms: ram_pct.map(|_| now_ms),
            ram_pct,
            cpu_sampled_at: cpu_pct.map(|_| now),
            cpu_observed_at_ms: cpu_pct.map(|_| now_ms),
            cpu_pct,
            ..HostLoad::default()
        });
    }

    #[cfg(test)]
    pub(crate) fn expire_cpu_sample_for_test(&self) {
        self.pressure.expire_cpu();
    }

    pub(crate) fn host_load(&self) -> (Option<f64>, Option<f64>) {
        self.host_load_at(std::time::Instant::now())
    }

    pub(crate) fn host_load_at(&self, now: std::time::Instant) -> (Option<f64>, Option<f64>) {
        self.pressure.load(now)
    }

    #[cfg_attr(not(test), allow(dead_code, reason = "wired by upcoming gate-wave orchestrator callers"))]
    pub(crate) fn set_wave_inhibit(&self, active: bool) {
        self.pressure.set_wave_inhibit(active);
    }

    pub(crate) fn sensor_envelopes_at(&self, now: Instant) -> HostSensorEnvelopes {
        self.pressure.envelopes(now)
    }

    pub(crate) fn emit_host_sample_if_ready(
        emitter: Option<&AnalyticsEmitter>,
        node: &str,
        weight_bp: i64,
        ram_pct: Option<f64>,
        cpu_pct: Option<f64>,
        now_ms: i64,
    ) {
        let (Some(ram), Some(cpu)) = (ram_pct, cpu_pct) else {
            return;
        };
        let event = AnalyticsEvent::HostSample(HostSampleFact {
            ts_ms: now_ms.max(0),
            node: node.to_owned(),
            ram_pct: ram,
            cpu_pct: cpu,
            weight_bp: weight_bp.max(1),
            heavy_jobs_cnt: 0,
            guard_breached: ram >= RAM_GUARD_PCT || cpu >= CPU_GUARD_PCT,
            peer_idle: None,
        });
        if let Some(tx) = emitter {
            tx.emit(event);
        } else {
            try_emit_global(event);
        }
    }

    pub(crate) fn snapshot(&self) -> Arc<Value> {
        let sensors = self.sensor_envelopes_at(Instant::now());
        self.published
            .snapshot_with(|rows| encode_history_with_sensors(rows, &sensors))
    }
}

#[cfg(test)]
fn encode_history(rows: Vec<Reading>) -> Value {
    encode_history_with_sensors(rows, &HostSensorEnvelopes::unknown())
}

fn encode_history_with_sensors(rows: Vec<Reading>, sensors: &HostSensorEnvelopes) -> Value {
    let mut value = empty_history();
    value["samples"] = Value::Array(rows.into_iter().map(Reading::into_json).collect());
    value["wave_inhibit"] = json!(sensors.wave_inhibit);
    value["sensors"] = json!(sensors);
    value
}

impl Drop for ResourceTelemetry {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analytics_sqlite::{
        AnalyticsStore, AnalyticsWorker, GroupBy, ScorecardQuery, day_range_to_utc_ms,
    };
    use crate::storage::tests::TempDir;
    use fw_meters::resource_monitor::ProcessIdentity;
    use std::sync::{Barrier, atomic::Ordering};

    const STEP_MS: u64 = 5_000;

    fn sample(bytes: u64) -> ProcessSample {
        ProcessSample {
            identity: ProcessIdentity {
                pid: 9,
                start_time_ms: 1_000,
            },
            cpu_percent: 12.5,
            resident_bytes: bytes,
        }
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
                        telemetry.snapshot()
                    })
                })
                .collect();
            let mut values = readers.into_iter().map(|reader| reader.join().unwrap());
            let first = values.next().unwrap();
            for other in values {
                assert!(Arc::ptr_eq(&first, &other));
            }
            first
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
        let value = publication.snapshot_with(|rows| {
            if !rows.is_empty() {
                publication.tick(STEP_MS + HISTORY_RETENTION_MS + 1, None);
            }
            encode_history(rows)
        });
        assert_eq!(*value, empty_history());
        assert!(Arc::ptr_eq(&value, &telemetry.snapshot()));
        assert_eq!(encodes(&telemetry), 2);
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
        // Suppressed while wave_inhibit is active; must not latch.
        alert.observe_with_inhibit(MemoryPressure::Critical, t0, true, &weak);
        assert!(!alert.latched);
        assert_eq!(alert.last_alert, None);
        // Once wave_inhibit clears, persistent Critical triggers and latches.
        alert.observe_with_inhibit(MemoryPressure::Critical, t0 + Duration::from_secs(1), false, &weak);
        assert!(alert.latched);
        assert_eq!(alert.last_alert, Some(t0 + Duration::from_secs(1)));
        // Recovery clears latch even if wave_inhibit is active again.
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
        // Neither partial reading should register another host.
        ResourceTelemetry::emit_host_sample_if_ready(
            Some(&tx),
            "cpu_only",
            100,
            None,
            Some(55.0),
            ts_ms,
        );
        ResourceTelemetry::emit_host_sample_if_ready(
            Some(&tx),
            "ram_only",
            100,
            Some(55.0),
            None,
            ts_ms,
        );
        // Empty sample is skipped; disconnected emitter fails open.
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
        let t0 = std::time::Instant::now();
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
}
