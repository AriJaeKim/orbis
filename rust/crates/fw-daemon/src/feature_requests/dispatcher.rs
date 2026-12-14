use super::*;

/// Receipt returned by a [`DispatchSink`] after successfully launching work for a feature request.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatchReceipt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_thread_id: Option<String>,
}

/// Injectable execution sink for [`FeatureRequestDispatcher`].
pub trait DispatchSink: Send + Sync {
    /// Dispatch a claimed [`FeatureRequestRecord`] and return a [`DispatchReceipt`],
    /// or an error string on transient/execution failure.
    fn dispatch(&self, record: &FeatureRequestRecord) -> Result<DispatchReceipt, String>;
}

/// Live status snapshot exposed by [`FeatureRequestDispatcher`] via `/v1/feature-requests`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeatureRequestDispatcherStatus {
    pub enabled: bool,
    pub in_flight: bool,
    pub dispatched_count: u64,
    pub last_tick_at: Option<i64>,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug)]
struct RetryBackoffState {
    attempts: u32,
    next_retry_at_ms: i64,
}

#[derive(Debug, Default)]
struct DispatcherInternalState {
    enabled: bool,
    in_flight: bool,
    dispatched_count: u64,
    last_tick_at: Option<i64>,
    last_error: Option<String>,
    backoff_by_id: HashMap<String, RetryBackoffState>,
}

struct InFlightGuard<'a>(&'a Mutex<DispatcherInternalState>);

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        let mut st = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.in_flight = false;
    }
}

fn compute_retry_backoff_ms(attempts: u32) -> i64 {
    let shift = attempts.saturating_sub(1).min(MAX_FR_RETRY_EXPONENT);
    let factor = 1u64.checked_shl(shift).unwrap_or(u64::MAX);
    let base_ms = u64::try_from(DEFAULT_FR_RETRY_BASE_BACKOFF.as_millis()).unwrap_or(15_000);
    let max_ms = u64::try_from(DEFAULT_FR_RETRY_MAX_BACKOFF.as_millis()).unwrap_or(300_000);
    let delay_ms = base_ms.saturating_mul(factor).min(max_ms);
    i64::try_from(delay_ms).unwrap_or(i64::MAX)
}

/// Bounded auto-dispatcher that drains ready `queued` items from [`FeatureRequestStore`].
pub struct FeatureRequestDispatcher {
    store: Arc<FeatureRequestStore>,
    toggles: Option<ToggleStore>,
    sink: Arc<dyn DispatchSink>,
    state: Mutex<DispatcherInternalState>,
}

impl FeatureRequestDispatcher {
    /// Construct a dispatcher backed by `store`, optional `toggles`, and `sink`.
    pub fn new(
        store: Arc<FeatureRequestStore>,
        toggles: Option<ToggleStore>,
        sink: Arc<dyn DispatchSink>,
    ) -> Self {
        let initial_enabled = toggles
            .as_ref()
            .map(|t| {
                t.load()
                    .map(|s| s.auto_dispatch_feature_requests)
                    .unwrap_or(false)
            })
            .unwrap_or(true);
        Self {
            store,
            toggles,
            sink,
            state: Mutex::new(DispatcherInternalState {
                enabled: initial_enabled,
                ..DispatcherInternalState::default()
            }),
        }
    }

    /// Return the current dispatcher status snapshot.
    pub fn status(&self) -> FeatureRequestDispatcherStatus {
        let live_enabled = self.toggles.as_ref().map(|t| {
            t.load()
                .map(|s| s.auto_dispatch_feature_requests)
                .unwrap_or(false)
        });
        let st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        FeatureRequestDispatcherStatus {
            enabled: live_enabled.unwrap_or(st.enabled),
            in_flight: st.in_flight,
            dispatched_count: st.dispatched_count,
            last_tick_at: st.last_tick_at,
            last_error: st.last_error.clone(),
        }
    }

    /// Record a panic or unexpected worker error in `last_error`.
    pub fn record_error(&self, msg: impl Into<String>, now_ms: i64) {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.last_tick_at = Some(now_ms);
        st.last_error = Some(msg.into());
    }

    /// Execute one bounded dispatch tick at `now_ms`.
    ///
    /// Picks at most one highest-priority `queued` item whose `depends_on` are all `done`
    /// and whose retry backoff has elapsed, transitions it atomically `queued -> dispatched`,
    /// invokes [`DispatchSink::dispatch`], and on transient error rolls it back to `queued`
    /// with bounded exponential retry backoff.
    pub fn tick(&self, now_ms: i64) -> Option<FeatureRequestRecord> {
        if let Some(ref toggles) = self.toggles {
            match toggles.load() {
                Ok(cfg) => {
                    let mut st = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    st.enabled = cfg.auto_dispatch_feature_requests;
                    if !cfg.auto_dispatch_feature_requests {
                        st.last_tick_at = Some(now_ms);
                        return None;
                    }
                }
                Err(err) => {
                    let mut st = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    st.enabled = false;
                    st.last_tick_at = Some(now_ms);
                    st.last_error = Some(format!("toggle store unavailable: {err}"));
                    return None;
                }
            }
        }

        let skip_ids: HashSet<String> = {
            let mut st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.enabled = true;
            st.backoff_by_id
                .retain(|_, entry| entry.next_retry_at_ms > now_ms);
            st.backoff_by_id.keys().cloned().collect()
        };

        let claimed = match self.store.claim_next_queued(now_ms, &skip_ids) {
            Ok(Some(rec)) => rec,
            Ok(None) => {
                let mut st = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                st.last_tick_at = Some(now_ms);
                return None;
            }
            Err(err) => {
                let mut st = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                st.last_tick_at = Some(now_ms);
                st.last_error = Some(err.to_string());
                return None;
            }
        };

        {
            let mut st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.in_flight = true;
        }
        let _in_flight_guard = InFlightGuard(&self.state);

        match self.sink.dispatch(&claimed) {
            Ok(receipt) => {
                let mut final_record = claimed.clone();
                if let Some(tid) = receipt
                    .target_thread_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                {
                    match self.store.update(
                        &claimed.id,
                        FeatureRequestPatch {
                            target_thread_id: Some(Some(tid)),
                            ..FeatureRequestPatch::default()
                        },
                        now_ms,
                    ) {
                        Ok(updated) => final_record = updated,
                        Err(err) => {
                            let mut st = self
                                .state
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            st.last_error = Some(format!(
                                "dispatched {} but failed recording target_thread_id: {err}",
                                claimed.id
                            ));
                            st.backoff_by_id.remove(&claimed.id);
                            st.dispatched_count += 1;
                            st.last_tick_at = Some(now_ms);
                            return Some(final_record);
                        }
                    }
                }
                let mut st = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                st.backoff_by_id.remove(&claimed.id);
                st.dispatched_count += 1;
                st.last_tick_at = Some(now_ms);
                st.last_error = None;
                Some(final_record)
            }
            Err(err_msg) => {
                let rollback = self.store.rollback_claim(&claimed);
                let mut st = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let entry =
                    st.backoff_by_id
                        .entry(claimed.id.clone())
                        .or_insert(RetryBackoffState {
                            attempts: 0,
                            next_retry_at_ms: now_ms,
                        });
                entry.attempts = entry.attempts.saturating_add(1);
                let delay_ms = compute_retry_backoff_ms(entry.attempts);
                entry.next_retry_at_ms = now_ms.saturating_add(delay_ms);
                st.last_tick_at = Some(now_ms);
                st.last_error = Some(match rollback {
                    Ok(_) => err_msg,
                    Err(rb_err) => format!("{err_msg} (rollback failed: {rb_err})"),
                });
                None
            }
        }
    }
}

/// Background worker thread that ticks [`FeatureRequestDispatcher`] on a fixed interval.
/// Stops and joins cleanly on [`FeatureRequestDispatcherWorker::shutdown`] or drop.
pub struct FeatureRequestDispatcherWorker {
    stop: Arc<AtomicBool>,
    wake: Arc<(Mutex<bool>, Condvar)>,
    handle: Option<thread::JoinHandle<()>>,
}

impl FeatureRequestDispatcherWorker {
    /// Spawn the background dispatcher thread polling every `interval`.
    pub fn spawn(
        dispatcher: Arc<FeatureRequestDispatcher>,
        interval: Duration,
    ) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let wake = Arc::new((Mutex::new(false), Condvar::new()));
        let worker_stop = Arc::clone(&stop);
        let worker_wake = Arc::clone(&wake);
        let handle = thread::Builder::new()
            .name(FR_DISPATCHER_THREAD_NAME.into())
            .spawn(move || {
                while !worker_stop.load(Ordering::Relaxed) {
                    let now_ms = Utc::now().timestamp_millis();
                    if catch_unwind(AssertUnwindSafe(|| {
                        let _ = dispatcher.tick(now_ms);
                    }))
                    .is_err()
                    {
                        eprintln!("fw-daemon: {FR_DISPATCH_OUTCOME_PANIC}");
                        dispatcher.record_error(FR_DISPATCH_OUTCOME_PANIC, now_ms);
                    }
                    if worker_stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let (lock, cvar) = &*worker_wake;
                    let mut notified = lock
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if !*notified && !worker_stop.load(Ordering::Relaxed) {
                        let (guard, _) = cvar
                            .wait_timeout(notified, interval)
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        notified = guard;
                    }
                    *notified = false;
                }
            })?;
        Ok(Self {
            stop,
            wake,
            handle: Some(handle),
        })
    }

    /// Signal the worker to stop and join its thread.
    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let (lock, cvar) = &*self.wake;
        {
            let mut notified = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *notified = true;
            cvar.notify_all();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for FeatureRequestDispatcherWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}
