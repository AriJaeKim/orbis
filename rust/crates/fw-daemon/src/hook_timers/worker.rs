//! Background thread that runs due hook timers.
#![forbid(unsafe_code)]

use super::*;
use crate::runtime::{
    admission::{AdmissionGate, WorkKind},
    interrupt,
};

const HOOK_TIMER_THREAD_NAME: &str = "fw-hook-timers";

/// Background worker thread that ticks [`HookTimerService`] on an interval and
/// wakes immediately when a manual run is queued.
pub struct HookTimerWorker {
    service: Arc<HookTimerService>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl HookTimerWorker {
    pub fn spawn(service: Arc<HookTimerService>, interval: Duration) -> io::Result<Self> {
        Self::spawn_gated(service, interval, AdmissionGate::default())
    }

    /// While `gate` is closed, only manual runs that were already accepted are run.
    pub fn spawn_gated(
        service: Arc<HookTimerService>,
        interval: Duration,
        gate: AdmissionGate,
    ) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let worker_service = Arc::clone(&service);
        let handle = thread::Builder::new()
            .name(HOOK_TIMER_THREAD_NAME.into())
            .spawn(move || {
                interrupt::install(&gate);
                while !worker_stop.load(Ordering::Relaxed) {
                    let now = Utc::now().timestamp_millis();
                    let report = match gate.try_enter(WorkKind::HookTimer) {
                        Ok(_permit) => worker_service.tick_with_stop(now, Some(&worker_stop)),
                        Err(_) => {
                            let _permit = gate.enter_accepted(WorkKind::HookTimer);
                            worker_service.drain_pending_with_stop(
                                now,
                                Some(&worker_stop),
                                HookTimerStore::exists_on_disk,
                            )
                        }
                    };
                    if let Some(err) = &report.store_error {
                        eprintln!("fw-daemon: hook timer tick store error: {err}");
                    }
                    worker_service.wait_for_work(interval, &worker_stop, report.retry_queue_len);
                }
            })?;
        Ok(Self {
            service,
            stop,
            handle: Some(handle),
        })
    }

    /// Asks the worker to stop after its current run, without waiting.
    pub(crate) fn request_stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.service.wake_waiter();
    }

    pub fn shutdown(&mut self) {
        self.request_stop();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for HookTimerWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}
