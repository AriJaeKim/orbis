use super::*;

/// Summary of one background hook-timer tick.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HookTimerTickReport {
    pub executed: usize,
    pub errors: usize,
    pub store_error: Option<String>,
    pub(super) retry_queue_len: Option<usize>,
}

/// Coordinates the persisted [`HookTimerStore`], manual run queue, and [`HookTimerExecutor`].
pub struct HookTimerService {
    store: HookTimerStore,
    executor: Box<dyn HookTimerExecutor>,
    manual_queue: Mutex<VecDeque<(HookTimerRecord, u64)>>,
    wakeup_lock: Mutex<()>,
    wakeup: Condvar,
}

impl HookTimerService {
    pub fn new(store: HookTimerStore, executor: Box<dyn HookTimerExecutor>) -> Self {
        Self {
            store,
            executor,
            manual_queue: Mutex::new(VecDeque::new()),
            wakeup_lock: Mutex::new(()),
            wakeup: Condvar::new(),
        }
    }

    pub fn with_subprocess_executor(store: HookTimerStore) -> Self {
        Self::new(store, Box::new(SubprocessHookTimerExecutor))
    }

    pub fn store(&self) -> &HookTimerStore {
        &self.store
    }

    /// Queue a manual run for `id` (non-blocking for HTTP handlers) and wake the worker thread.
    pub fn request_run(
        &self,
        id: &str,
        now_ms: i64,
    ) -> Result<HookTimerRecord, HookTimerError> {
        let mut queue = self
            .manual_queue
            .lock()
            .map_err(|_| HookTimerError::Io("manual queue lock poisoned".into()))?;
        if queue.len() >= MAX_PENDING_MANUAL_HOOK_RUNS {
            return Err(HookTimerError::Backlogged);
        }
        let (record, run_number) = self.store.claim_manual(id, now_ms)?;
        queue.push_back((record.clone(), run_number));
        drop(queue);
        self.wake_waiter();
        Ok(record)
    }

    /// Synchronously claim and execute `id` right now, persisting its redacted run log.
    pub fn run_timer_now(
        &self,
        id: &str,
        now_ms: i64,
    ) -> Result<HookTimerRunLog, HookTimerError> {
        let (record, run_number) = self.store.claim_manual(id, now_ms)?;
        let result = self.execute_guarded(&record, now_ms);
        self.store
            .record_run_result(&record.id, run_number, result)?
            .ok_or(HookTimerError::NotFound(record.id))
    }

    /// Drain queued manual runs and execute all due active timers as of `now_ms`.
    pub fn tick(&self, now_ms: i64) -> HookTimerTickReport {
        self.tick_with_stop(now_ms, None)
    }

    fn tick_with_stop(&self, now_ms: i64, stop: Option<&AtomicBool>) -> HookTimerTickReport {
        if self.store.paused() {
            return HookTimerTickReport::default();
        }
        let mut report = self.drain_pending_with_stop(now_ms, stop, HookTimerStore::exists_on_disk);
        if stop.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return report;
        }
        let mut claimed_ids = std::collections::BTreeSet::new();
        loop {
            if stop.is_some_and(|flag| flag.load(Ordering::Relaxed)) || self.store.paused() {
                break;
            }
            match self.store.claim_next_due(now_ms, &claimed_ids) {
                Ok(Some(claim)) => {
                    claimed_ids.insert(claim.record.id.clone());
                    let Some(result) = self.execute_if_unpaused(&claim.record, now_ms) else {
                        if let Err(err) = self.store.release_unstarted_claim(&claim) {
                            report.store_error = Some(err.to_string());
                        }
                        break;
                    };
                    if result.status.is_error() {
                        report.errors += 1;
                    }
                    report.executed += 1;
                    if let Err(err) =
                        self.store
                            .record_run_result(&claim.record.id, claim.run_number, result)
                    {
                        report.store_error = Some(err.to_string());
                    }
                }
                Ok(None) => break,
                Err(err) => {
                    report.store_error = Some(err.to_string());
                    break;
                }
            }
        }
        report
    }

    /// Drain all queued manual runs without claiming scheduled timers.
    pub fn drain_pending(&self, now_ms: i64) -> HookTimerTickReport {
        self.drain_pending_with_stop(now_ms, None, HookTimerStore::exists_on_disk)
    }

    pub(super) fn drain_pending_with_stop(
        &self,
        now_ms: i64,
        stop: Option<&AtomicBool>,
        exists: impl Fn(&HookTimerStore, &str) -> Result<bool, HookTimerError>,
    ) -> HookTimerTickReport {
        let mut report = HookTimerTickReport::default();
        loop {
            if stop.is_some_and(|flag| flag.load(Ordering::Relaxed)) || self.store.paused() {
                break;
            }
            let next = self.manual_queue.lock().ok().and_then(|mut queue| {
                // Include the run we may restore, but exclude arrivals during the disk read.
                let baseline = queue.len();
                queue.pop_front().map(|run| (run, baseline))
            });
            let Some(((record, run_number), baseline)) = next else {
                break;
            };
            // A queued run can outlive its timer while ESTOP holds it; deletion cancels it.
            match exists(&self.store, &record.id) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(err) => {
                    // Unknown is not deleted: keep the claimed run at the head.
                    report.store_error = Some(err.to_string());
                    if let Ok(mut queue) = self.manual_queue.lock() {
                        queue.push_front((record, run_number));
                        report.retry_queue_len = Some(baseline);
                    }
                    break;
                }
            }
            let Some(result) = self.execute_if_unpaused(&record, now_ms) else {
                // ESTOP engaged after the pop: keep the claimed run at the head.
                if let Ok(mut queue) = self.manual_queue.lock() {
                    queue.push_front((record, run_number));
                }
                break;
            };
            if result.status.is_error() {
                report.errors += 1;
            }
            report.executed += 1;
            if let Err(err) = self
                .store
                .record_run_result(&record.id, run_number, result)
            {
                report.store_error = Some(err.to_string());
            }
        }
        report
    }

    pub fn pending_runs(&self) -> usize {
        self.manual_queue.lock().map(|q| q.len()).unwrap_or(0)
    }

    fn execute_if_unpaused(
        &self,
        record: &HookTimerRecord,
        now_ms: i64,
    ) -> Option<HookExecutionResult> {
        if self.store.paused() {
            return None;
        }
        Some(match catch_unwind(AssertUnwindSafe(|| self.executor.execute(record, now_ms))) {
            Ok(res) => res,
            Err(_) => executor::spawn_error_result(now_ms, EXECUTOR_PANIC_SUMMARY.to_owned()),
        })
    }

    fn execute_guarded(&self, record: &HookTimerRecord, now_ms: i64) -> HookExecutionResult {
        self.execute_if_unpaused(record, now_ms)
            .unwrap_or_else(|| executor::spawn_error_result(now_ms, crate::estop::BLOCKED.into()))
    }

    /// `backoff` is the queue length left by a failed tick: those runs wait out the
    /// interval so a failing store is not retried in a tight loop, but a run queued
    /// since then is picked up at once.
    pub(super) fn wait_for_work(
        &self,
        timeout: Duration,
        stop: &AtomicBool,
        backoff: Option<usize>,
    ) {
        let ready = || self.pending_runs() > backoff.unwrap_or(0) && !self.store.paused();
        if stop.load(Ordering::Relaxed) || ready() {
            return;
        }
        if let Ok(guard) = self.wakeup_lock.lock() {
            if stop.load(Ordering::Relaxed) || ready() {
                return;
            }
            let _ = self.wakeup.wait_timeout(guard, timeout);
        }
    }

    fn wake_waiter(&self) {
        if let Ok(_guard) = self.wakeup_lock.lock() {
            self.wakeup.notify_all();
        }
    }
}

/// How the HTTP layer reaches hook timers. Anything other than `Ready` answers `503`.
#[derive(Clone, Default)]
pub enum HookTimerAccess {
    #[default]
    Disabled,
    StoreUnavailable,
    Ready(Arc<HookTimerService>),
}

impl HookTimerAccess {
    /// Open `<state_dir>/hook-timers.json` with the production subprocess executor.
    pub fn open(state_dir: &Path) -> Self {
        Self::open_with_executor(state_dir, Box::new(SubprocessHookTimerExecutor))
    }

    /// Open `<state_dir>/hook-timers.json` with a custom [`HookTimerExecutor`].
    pub fn open_with_executor(
        state_dir: &Path,
        executor: Box<dyn HookTimerExecutor>,
    ) -> Self {
        match HookTimerStore::open(state_dir.join(HOOK_TIMERS_FILE_NAME)) {
            Ok(store) => Self::Ready(Arc::new(HookTimerService::new(store, executor))),
            Err(err) => {
                eprintln!("fw-daemon: failed to open hook timers store: {err}");
                Self::StoreUnavailable
            }
        }
    }

    pub fn service(&self) -> Option<&Arc<HookTimerService>> {
        match self {
            Self::Ready(service) => Some(service),
            Self::Disabled | Self::StoreUnavailable => None,
        }
    }
}

/// Background worker thread that ticks [`HookTimerService`] on an interval and
/// wakes immediately when a manual run is queued.
pub struct HookTimerWorker {
    service: Arc<HookTimerService>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl HookTimerWorker {
    pub fn spawn(service: Arc<HookTimerService>, interval: Duration) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let worker_service = Arc::clone(&service);
        let handle = thread::Builder::new()
            .name(HOOK_TIMER_THREAD_NAME.into())
            .spawn(move || {
                while !worker_stop.load(Ordering::Relaxed) {
                    let report =
                        worker_service.tick_with_stop(Utc::now().timestamp_millis(), Some(&worker_stop));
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

    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.service.wake_waiter();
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
