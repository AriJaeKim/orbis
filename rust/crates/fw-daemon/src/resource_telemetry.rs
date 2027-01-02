//! Sample the daemon process outside the HTTP request path.
#![forbid(unsafe_code)]

use crate::analytics_sqlite::{AnalyticsEmitter, AnalyticsEvent, HostSampleFact, try_emit_global};
use crate::host::CpuProbeOutcome;
use fw_http_proto::SCHEMA_VERSION;
use fw_meters::resource_monitor::{
    HISTORY_RETENTION_MS, History, ProcessSample, ProcessSampler, Snapshot,
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError, RwLock, mpsc},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const SAMPLE_INTERVAL: Duration = Duration::from_secs(5);
const MAX_HOST_SAMPLE_AGE: Duration = crate::host::CPU_SAMPLE_MAX_AGE;
const RAM_GUARD_PCT: f64 = 85.0;
const CPU_GUARD_PCT: f64 = 90.0;

pub(crate) fn empty_history() -> Value {
    encode_snapshot(&[], &HostSensorEnvelopes::unknown())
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
    // Cache ONLY the encoded `samples` array per process-history generation so
    // `snapshot()` always attaches fresh `wave_inhibit` and `sensors` envelopes.
    encoded: Mutex<Option<(u64, Arc<Vec<Value>>)>>,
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

    fn samples_with(&self, encode: impl Fn(Vec<Reading>) -> Vec<Value>) -> Arc<Vec<Value>> {
        let mut cache = self.encoded.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            let (generation, rows) = {
                let history = self.history.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some((generation, samples)) = &*cache
                    && *generation == history.generation
                {
                    return Arc::clone(samples);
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
            let samples = Arc::new(encode(rows));
            // A tick can advance the window while JSON rows are being built.
            let history = self.history.lock().unwrap_or_else(PoisonError::into_inner);
            if generation == history.generation {
                let previous = cache.replace((generation, Arc::clone(&samples)));
                drop(history);
                drop(previous);
                return samples;
            }
        }
    }

    fn samples(&self) -> Arc<Vec<Value>> {
        self.samples_with(encode_samples)
    }
}

fn valid_process_cpu_pct(pct: f64) -> bool {
    pct.is_finite() && pct >= 0.0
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
        |pct| valid_process_cpu_pct(*pct),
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
pub(crate) use envelope::{
    CPU_RAM_TTL_SECS, DISK_TTL_SECS, GPU_TTL_SECS, HostSensorEnvelopes, PROCESS_TTL_SECS,
    SensorEnvelope, from_pct_age,
};
#[cfg(test)]
pub(crate) use envelope::{STALE_WINDOW_MULTIPLIER, SensorState};
mod pressure;
pub(crate) use pressure::{Background, Cadence, LiveTrim, Pressure, ProbeReading, WaveInhibitGuard};

pub const DEFAULT_MAX_NODE_RAM_PCT: f64 = 85.0;
pub const DEFAULT_MAX_NODE_CPU_PCT: f64 = 85.0;

#[derive(Default)]
struct HostLoad {
    ram_sampled_at: Option<Instant>,
    ram_observed_at_ms: Option<u64>,
    ram_pct: Option<f64>,
    ram_error: bool,
    cpu_sampled_at: Option<Instant>,
    cpu_observed_at_ms: Option<u64>,
    cpu_pct: Option<f64>,
    cpu_error: bool,
    disk_sampled_at: Option<Instant>,
    disk_observed_at_ms: Option<u64>,
    disk_pct: Option<f64>,
    disk_error: bool,
    gpu_sampled_at: Option<Instant>,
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
            && self
                .last_alert
                .is_none_or(|last| now.duration_since(last) >= CRITICAL_ALERT_COOLDOWN)
            && let Some(sender) = push.upgrade()
        {
            sender.alert(crate::push_notify::Severity::Critical);
            self.latched = true;
            self.last_alert = Some(now);
        }
    }
}

fn primary_disk_path(hint: Option<&Path>) -> &Path {
    if let Some(dir) = hint.filter(|p| !p.as_os_str().is_empty() && p.exists()) {
        return dir;
    }
    if cfg!(windows) {
        Path::new("C:\\")
    } else {
        Path::new("/")
    }
}

fn probe_ram() -> (Option<crate::host::MemorySnapshot>, ProbeReading) {
    match crate::host::sample_memory() {
        Some(sample) => (Some(sample), ProbeReading::Sample(sample.used_percent)),
        None if cfg!(any(windows, target_os = "linux", target_os = "macos")) => {
            (None, ProbeReading::Failed)
        }
        None => (None, ProbeReading::Unsupported),
    }
}

fn probe_disk(hint: Option<&Path>) -> ProbeReading {
    match crate::host::sample_disk(primary_disk_path(hint)) {
        Some(sample) => ProbeReading::Sample(sample.used_pct),
        None if cfg!(any(windows, unix)) => ProbeReading::Failed,
        None => ProbeReading::Unsupported,
    }
}

pub(crate) type ExternalWaveProbe = Box<dyn Fn() -> bool + Send>;

impl ResourceTelemetry {
    pub(crate) fn spawn_with_daemon_dir(
        daemon_dir: Option<PathBuf>,
        wave_probe: Option<ExternalWaveProbe>,
        push: std::sync::Weak<crate::push_notify::PushSender>,
    ) -> Self {
        Self::spawn_with_analytics(None, "local".to_owned(), 100, daemon_dir, wave_probe, push)
    }

    pub(crate) fn spawn_with_analytics(
        analytics: Option<AnalyticsEmitter>,
        node_label: String,
        weight_bp: i64,
        daemon_dir: Option<PathBuf>,
        wave_probe: Option<ExternalWaveProbe>,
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
                    let now_ms = now_i64 as u64;
                    let now_inst = Instant::now();
                    if let Some(probe) = wave_probe.as_ref() {
                        host_output.set_wave_inhibit_at(
                            probe(),
                            now_inst,
                            pressure::WAVE_INHIBIT_EXTERNAL_TTL,
                        );
                    }
                    let (memory, ram_probe) = probe_ram();
                    if let Some(sample) = memory {
                        memory_alert.observe_with_inhibit(
                            sample.pressure,
                            now_inst,
                            host_output.wave_inhibit_at(now_inst),
                            &push,
                        );
                    }
                    let cpu_probe = crate::host::probe_cpu_reading(now_inst, now_ms);
                    let disk_probe = probe_disk(daemon_dir.as_deref());
                    host_output.record_probes(now_inst, now_ms, ram_probe, cpu_probe, disk_probe);

                    let ram_pct = memory.map(|sample| sample.used_percent);
                    let cpu_pct = match cpu_probe {
                        CpuProbeOutcome::Sample(r) => Some(r.pct),
                        _ => None,
                    };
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
                    output.tick(now_ms, sample);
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
        self.sample_at_for_test(Some(ram_pct), cpu_pct.into(), Instant::now());
    }

    #[cfg(test)]
    pub(crate) fn sample_at_for_test(
        &self,
        ram_pct: Option<f64>,
        cpu_pct: Option<f64>,
        now: Instant,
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
        self.host_load_at(Instant::now())
    }

    pub(crate) fn host_load_at(&self, now: Instant) -> (Option<f64>, Option<f64>) {
        self.pressure.load(now)
    }

    pub(crate) fn set_wave_inhibit(&self, active: bool) {
        self.pressure.set_wave_inhibit(active);
    }

    pub(crate) fn inhibit_wave(&self) -> WaveInhibitGuard {
        self.pressure.inhibit_wave()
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
        let samples = self.published.samples();
        let sensors = self.sensor_envelopes_at(Instant::now());
        Arc::new(encode_snapshot(samples.as_slice(), &sensors))
    }
}

fn encode_samples(rows: Vec<Reading>) -> Vec<Value> {
    rows.into_iter().map(Reading::into_json).collect()
}

fn encode_snapshot(samples: &[Value], sensors: &HostSensorEnvelopes) -> Value {
    json!({
        "schema_version": SCHEMA_VERSION,
        "samples": samples,
        "wave_inhibit": sensors.wave_inhibit,
        "sensors": sensors,
    })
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
mod tests;
