//! Scheduler access and background worker lifecycle.

use super::*;
use chrono::Utc;
use std::{
    io,
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    thread,
};

/// Only the primary exposes the background-ticking scheduler worker.
/// `EditOnly` (shared-state) daemons never run background ticks, and only
/// permit manual `Run Now` when an executing dispatcher is wired.
#[derive(Clone, Default)]
pub enum ScheduleAccess {
    /// `daemon_schedules.enabled` is not `true` (the default).
    #[default]
    Disabled,
    /// Enabled, but `schedules.json` could not be read or is corrupt. The file
    /// is left untouched and nothing is scheduled until it is repaired.
    StoreUnavailable,
    EditOnly(Arc<ScheduleService>),
    Ready(Arc<ScheduleService>),
}

impl ScheduleAccess {
    /// Open the persisted store in `state_dir` with the built-in record-only
    /// dispatcher. Fails closed to [`ScheduleAccess::StoreUnavailable`].
    pub fn open(state_dir: &Path) -> Self {
        Self::open_with_dispatcher(state_dir, Box::new(RecordOnlyDispatcher))
    }

    /// Open the persisted store in `state_dir` with a custom [`ScheduleDispatcher`].
    /// Fails closed to [`ScheduleAccess::StoreUnavailable`].
    pub fn open_with_dispatcher(state_dir: &Path, dispatcher: Box<dyn ScheduleDispatcher>) -> Self {
        Self::open_with_limits(
            state_dir,
            dispatcher,
            ScheduleResourceLimits::default(),
            None,
        )
    }

    /// [`ScheduleAccess::open_with_dispatcher`] with the resource guards the daemon
    /// runs with: per-tick dispatch cap, host RAM ceiling and its reader.
    pub fn open_with_limits(
        state_dir: &Path,
        dispatcher: Box<dyn ScheduleDispatcher>,
        limits: ScheduleResourceLimits,
        ram_probe: Option<RamProbe>,
    ) -> Self {
        match ScheduleStore::open(state_dir.join(SCHEDULES_FILE_NAME)) {
            Ok(store) => Self::Ready(Arc::new({
                let service = ScheduleService::new(store, dispatcher).with_resource_limits(limits);
                let service = match ram_probe {
                    Some(probe) => service.with_ram_probe(probe),
                    None => service,
                };
                service
                    .with_modular_choices(crate::modular_choices::ModularChoicesStore::new(
                        state_dir,
                    ))
                    .with_keep_awake(crate::keep_awake::KeepAwake::new(Duration::from_secs(
                        crate::keep_awake::DEFAULT_RELEASE_GRACE_SECS,
                    )))
            })),
            Err(err) => {
                eprintln!("fw-daemon: failed to open schedules store: {err}");
                Self::StoreUnavailable
            }
        }
    }

    pub(crate) fn into_edit_only(self) -> Self {
        match self {
            Self::Ready(service) => Self::EditOnly(service),
            other => other,
        }
    }

    #[cfg(test)]
    pub(crate) fn edit_only(state_dir: &Path) -> Self {
        Self::open(state_dir).into_edit_only()
    }

    pub fn service(&self) -> Option<&Arc<ScheduleService>> {
        match self {
            Self::Ready(service) => Some(service),
            Self::Disabled | Self::StoreUnavailable | Self::EditOnly(_) => None,
        }
    }

    /// Manual-run service for `EditOnly` daemons with an executing dispatcher.
    /// Returns `None` for record-only or non-`EditOnly` accesses.
    pub(crate) fn manual_run_service(&self) -> Option<&Arc<ScheduleService>> {
        match self {
            Self::EditOnly(service) if service.dispatcher_executes() => Some(service),
            _ => None,
        }
    }
}

impl ScheduleService {
    /// Block until a manual run is queued, a deferred manual retry/commit is
    /// due, or `stop` is set. Idle queues wait indefinitely with zero polling.
    fn wait_for_manual_work(&self, stop: &AtomicBool) {
        const RETRY_FLOOR_MS: i64 = 250;
        const RETRY_CEILING_MS: i64 = 5_000;
        const COMMIT_RETRY_MS: u64 = 1_000;

        let pending = self.lock_pending();
        if !pending.is_empty() || stop.load(Ordering::Relaxed) {
            return;
        }
        let retry_wait = {
            let retries = self.lock_retries();
            if let Some(earliest) = retries.waiting.iter().map(|e| e.ready_at_ms).min() {
                let delta_ms = earliest.saturating_sub(Utc::now().timestamp_millis());
                Some(Duration::from_millis(
                    delta_ms.clamp(RETRY_FLOOR_MS, RETRY_CEILING_MS) as u64,
                ))
            } else if !retries.pending_commits.is_empty() || !retries.pending_outputs.is_empty() {
                Some(Duration::from_millis(COMMIT_RETRY_MS))
            } else {
                None
            }
        };
        if let Some(timeout) = retry_wait {
            drop(self.wake.wait_timeout_while(pending, timeout, |pending| {
                pending.is_empty() && !stop.load(Ordering::Relaxed)
            }));
        } else {
            drop(self.wake.wait_while(pending, |pending| {
                pending.is_empty() && !stop.load(Ordering::Relaxed)
            }));
        }
    }
}

/// Background scheduler thread: one [`ScheduleService::tick`] per interval, and
/// at once when a manual run is queued. Stops and joins on shutdown or drop.
pub struct SchedulerWorker {
    service: Arc<ScheduleService>,
    stop: Arc<AtomicBool>,
    pub(in crate::schedules) handle: Option<thread::JoinHandle<()>>,
}

impl SchedulerWorker {
    pub fn spawn(service: Arc<ScheduleService>, interval: Duration) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let worker_service = Arc::clone(&service);
        let handle = thread::Builder::new()
            .name(SCHEDULER_THREAD_NAME.into())
            .spawn(move || {
                let run_guarded =
                    |f: &dyn Fn() -> ScheduleTickReport| match catch_unwind(AssertUnwindSafe(f)) {
                        Ok(report) => {
                            if let Some(err) = &report.store_error {
                                eprintln!("fw-daemon: scheduler tick store error: {err}");
                            }
                        }
                        Err(_) => {
                            eprintln!("fw-daemon: scheduler tick panicked");
                            // The unwound tick may have drained queues or persisted a batch.
                            worker_service.lock_retries().recover_orphans = true;
                            worker_service.record_last_tick(ScheduleTickReport {
                                store_error: Some(SCHEDULE_OUTCOME_PANIC.to_owned()),
                                ..ScheduleTickReport::default()
                            });
                        }
                    };
                while !worker_stop.load(Ordering::Relaxed) {
                    run_guarded(&|| worker_service.tick(Utc::now().timestamp_millis()));
                    worker_service.wait_for_work(interval, &worker_stop);
                }
                while !worker_service.lock_pending().is_empty() {
                    run_guarded(&|| worker_service.drain_pending(Utc::now().timestamp_millis()));
                }
                run_guarded(&|| {
                    let mut r = ScheduleTickReport::default();
                    worker_service.flush_pending_commits(&mut r);
                    r
                });
            })?;
        Ok(Self {
            service,
            stop,
            handle: Some(handle),
        })
    }

    /// Manual-only worker for `EditOnly` (shared-state) daemons: wakes only for
    /// explicit manual runs queued on this process, never acquires the primary
    /// scheduler's `schedules.worker.lock`, never reconciles another daemon's
    /// pending entries, and never polls cadence-due schedules or catalog loops.
    pub fn spawn_manual(service: Arc<ScheduleService>) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let worker_service = Arc::clone(&service);
        let handle = thread::Builder::new()
            .name(SCHEDULER_THREAD_NAME.into())
            .spawn(move || {
                let run_guarded =
                    |f: &dyn Fn() -> ScheduleTickReport| match catch_unwind(AssertUnwindSafe(f)) {
                        Ok(report) => {
                            if let Some(err) = &report.store_error {
                                eprintln!("fw-daemon: manual schedule run store error: {err}");
                            }
                        }
                        Err(_) => {
                            eprintln!("fw-daemon: manual schedule run panicked");
                        }
                    };
                while !worker_stop.load(Ordering::Relaxed) {
                    worker_service.wait_for_manual_work(&worker_stop);
                    if worker_stop.load(Ordering::Relaxed) {
                        break;
                    }
                    run_guarded(&|| worker_service.drain_manual(Utc::now().timestamp_millis()));
                }
                while !worker_service.lock_pending().is_empty() {
                    run_guarded(&|| worker_service.drain_manual(Utc::now().timestamp_millis()));
                }
                run_guarded(&|| {
                    let mut r = ScheduleTickReport::default();
                    worker_service.flush_pending_commits(&mut r);
                    r
                });
            })?;
        Ok(Self {
            service,
            stop,
            handle: Some(handle),
        })
    }

    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.service.wake_waiter();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for SchedulerWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}
