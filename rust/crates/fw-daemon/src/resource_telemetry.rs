//! Sample the daemon process outside the HTTP request path.
#![forbid(unsafe_code)]

use crate::analytics_sqlite::{AnalyticsEmitter, AnalyticsEvent, HostSampleFact, try_emit_global};
use fw_http_proto::SCHEMA_VERSION;
use fw_meters::resource_monitor::{HISTORY_RETENTION_MS, History, ProcessSampler, Snapshot};
use serde_json::{Value, json};
use std::{
    sync::{Arc, RwLock, mpsc},
    thread::{self, JoinHandle},
    time::Duration,
};

const SAMPLE_INTERVAL: Duration = Duration::from_secs(5);
const MAX_HOST_SAMPLE_AGE: Duration = crate::host::CPU_SAMPLE_MAX_AGE;
const RAM_GUARD_PCT: f64 = 85.0;
const CPU_GUARD_PCT: f64 = 90.0;

pub(crate) fn empty_history() -> Value {
    json!({ "schema_version": SCHEMA_VERSION, "samples": [] })
}

pub(crate) fn latest(history: &Value, now_ms: u64) -> Value {
    let sample = history["samples"].as_array().and_then(|samples| samples.last());
    let age_ms = sample
        .and_then(|sample| sample["sampled_at_ms"].as_u64())
        .map(|timestamp| now_ms.saturating_sub(timestamp));
    json!({"schema_version": SCHEMA_VERSION, "sample": sample, "age_ms": age_ms})
}

struct HostLoad {
    ram_sampled_at: Option<std::time::Instant>,
    ram_pct: Option<f64>,
    cpu_sampled_at: Option<std::time::Instant>,
    cpu_pct: Option<f64>,
}

pub(crate) struct ResourceTelemetry {
    published: Arc<RwLock<Arc<Value>>>,
    host_load: Arc<RwLock<Option<HostLoad>>>,
    stop: mpsc::Sender<()>,
    worker: Option<JoinHandle<()>>,
}

impl ResourceTelemetry {
    pub(crate) fn spawn() -> Self {
        Self::spawn_with_analytics(None, "local".to_owned(), 100)
    }

    pub(crate) fn spawn_with_analytics(
        analytics: Option<AnalyticsEmitter>,
        node_label: String,
        weight_bp: i64,
    ) -> Self {
        let published = Arc::new(RwLock::new(Arc::new(empty_history())));
        let (stop, receiver) = mpsc::channel();
        let output = Arc::clone(&published);
        let host_load = Arc::new(RwLock::new(None));
        let host_output = Arc::clone(&host_load);
        let worker = thread::Builder::new()
            .name("fw-resource-telemetry".into())
            .spawn(move || {
                let mut sampler = None;
                let mut history = History::default();
                while matches!(receiver.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                    let ram_pct = crate::host::sample_memory().map(|sample| sample.used_percent);
                    let ram_sampled_at = ram_pct.map(|_| std::time::Instant::now());
                    let cpu_reading = crate::host::sample_cpu_reading();
                    let (cpu_pct, cpu_sampled_at) = match cpu_reading {
                        Some((pct, at)) => (Some(pct), Some(at)),
                        None => (None, None),
                    };
                    *host_output
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(HostLoad {
                        ram_sampled_at,
                        ram_pct,
                        cpu_sampled_at,
                        cpu_pct,
                    });
                    sampler = sampler.or_else(|| ProcessSampler::attach(std::process::id()));
                    let sample = sampler.as_mut().and_then(ProcessSampler::sample);
                    let now_i64 = chrono::Utc::now().timestamp_millis().max(0);
                    let now = now_i64 as u64;
                    Self::emit_host_sample_if_ready(
                        analytics.as_ref(),
                        &node_label,
                        weight_bp,
                        ram_pct,
                        cpu_pct,
                        now_i64,
                    );
                    if let Some(sample) = sample {
                        history.record(Snapshot {
                            sampled_at_ms: now,
                            processes: Box::new([sample]),
                        });
                    } else {
                        sampler = None;
                    }
                    let samples: Vec<_> = history
                        .window(now, HISTORY_RETENTION_MS)
                        .map(|snapshot| {
                            let process = &snapshot.processes[0];
                            json!({
                                "sampled_at_ms": snapshot.sampled_at_ms,
                                "pid": process.identity.pid,
                                "start_time_ms": process.identity.start_time_ms,
                                "cpu_percent": process.cpu_percent,
                                "resident_bytes": process.resident_bytes,
                            })
                        })
                        .collect();
                    *output
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) =
                        Arc::new(json!({ "schema_version": SCHEMA_VERSION, "samples": samples }));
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
            host_load,
            stop,
            worker,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_host_sample_for_test(ram_pct: f64, cpu_pct: impl Into<Option<f64>>) -> Self {
        let (stop, _) = mpsc::channel();
        let telemetry = Self {
            published: Arc::new(RwLock::new(Arc::new(empty_history()))),
            host_load: Arc::default(),
            stop,
            worker: None,
        };
        telemetry.set_host_sample_for_test(ram_pct, cpu_pct);
        telemetry
    }

    #[cfg(test)]
    pub(crate) fn set_host_sample_for_test(&self, ram_pct: f64, cpu_pct: impl Into<Option<f64>>) {
        let now = std::time::Instant::now();
        let cpu_pct = cpu_pct.into();
        *self.host_load.write().unwrap() = Some(HostLoad {
            ram_sampled_at: Some(now),
            ram_pct: Some(ram_pct),
            cpu_sampled_at: cpu_pct.map(|_| now),
            cpu_pct,
        });
    }

    #[cfg(test)]
    pub(crate) fn expire_cpu_sample_for_test(&self) {
        if let Some(sample) = self.host_load.write().unwrap().as_mut() {
            sample.cpu_sampled_at = std::time::Instant::now().checked_sub(MAX_HOST_SAMPLE_AGE);
        }
    }

    pub(crate) fn host_load(&self) -> (Option<f64>, Option<f64>) {
        self.host_load_at(std::time::Instant::now())
    }

    pub(crate) fn host_load_at(&self, now: std::time::Instant) -> (Option<f64>, Option<f64>) {
        self.host_load
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|sample| {
                let ram = sample.ram_pct.filter(|_| {
                    sample
                        .ram_sampled_at
                        .is_some_and(|at| now.saturating_duration_since(at) < MAX_HOST_SAMPLE_AGE)
                });
                let cpu = sample.cpu_pct.filter(|_| {
                    sample
                        .cpu_sampled_at
                        .is_some_and(|at| now.saturating_duration_since(at) < MAX_HOST_SAMPLE_AGE)
                });
                (ram, cpu)
            })
            .unwrap_or_default()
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
        Arc::clone(
            &self
                .published
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }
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

    #[test]
    fn latest_reports_age_without_history() {
        assert_eq!(latest(&empty_history(), 20),
            json!({"schema_version": SCHEMA_VERSION, "sample": null, "age_ms": null}));
        let history = json!({"samples": [{"sampled_at_ms": 5}, {"sampled_at_ms": 12, "pid": 9}]});
        assert_eq!(latest(&history, 20),
            json!({"schema_version": SCHEMA_VERSION, "sample": history["samples"][1], "age_ms": 8}));
        assert_eq!(latest(&history, 10)["age_ms"], 0);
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
            published: Arc::new(RwLock::new(Arc::new(empty_history()))),
            host_load: Arc::default(),
            stop,
            worker: None,
        };
        let t0 = std::time::Instant::now();
        *telemetry.host_load.write().unwrap() = Some(HostLoad {
            ram_sampled_at: Some(t0 + Duration::from_secs(10)),
            ram_pct: Some(52.0),
            cpu_sampled_at: Some(t0),
            cpu_pct: Some(41.0),
        });
        assert_eq!(telemetry.host_load_at(t0 + Duration::from_secs(14)), (Some(52.0), Some(41.0)));
        assert_eq!(telemetry.host_load_at(t0 + Duration::from_secs(15)), (Some(52.0), None));
        assert_eq!(telemetry.host_load_at(t0 + Duration::from_secs(25)), (None, None));
    }
}
