//! Sample the daemon process outside the HTTP request path.
#![forbid(unsafe_code)]

use crate::http::SCHEMA_VERSION;
use fw_meters::resource_monitor::{HISTORY_RETENTION_MS, History, ProcessSampler, Snapshot};
use serde_json::{Value, json};
use std::{
    sync::{Arc, RwLock, mpsc},
    thread::{self, JoinHandle},
    time::Duration,
};

const SAMPLE_INTERVAL: Duration = Duration::from_secs(5);

pub(crate) fn empty_history() -> Value {
    json!({ "schema_version": SCHEMA_VERSION, "samples": [] })
}

pub(crate) struct ResourceTelemetry {
    published: Arc<RwLock<Arc<Value>>>,
    stop: mpsc::Sender<()>,
    worker: Option<JoinHandle<()>>,
}

impl ResourceTelemetry {
    pub(crate) fn spawn() -> Self {
        let published = Arc::new(RwLock::new(Arc::new(empty_history())));
        let (stop, receiver) = mpsc::channel();
        let output = Arc::clone(&published);
        let worker = thread::Builder::new()
            .name("fw-resource-telemetry".into())
            .spawn(move || {
                let mut sampler = None;
                let mut history = History::default();
                while matches!(receiver.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                    sampler = sampler.or_else(|| ProcessSampler::attach(std::process::id()));
                    let sample = sampler.as_mut().and_then(ProcessSampler::sample);
                    let now = chrono::Utc::now().timestamp_millis().max(0) as u64;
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
            stop,
            worker,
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
