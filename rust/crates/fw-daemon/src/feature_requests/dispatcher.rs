//! Bounded auto-dispatcher for queued feature requests.
#![forbid(unsafe_code)]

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
    /// Settings evaluated at the last worker tick, absent before the first tick.
    #[serde(default)]
    pub runtime: Option<SubsystemRuntimeState>,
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
    runtime: Option<SubsystemRuntimeState>,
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

fn retry_delay_ms(attempts: u32) -> i64 {
    fw_core::backoff::exponential_backoff_ms(
        attempts,
        u64::try_from(DEFAULT_FR_RETRY_BASE_BACKOFF.as_millis()).unwrap_or(15_000),
        u64::try_from(DEFAULT_FR_RETRY_MAX_BACKOFF.as_millis()).unwrap_or(300_000),
    )
}

/// Bounded auto-dispatcher that drains ready `queued` items from [`FeatureRequestStore`].
pub struct FeatureRequestDispatcher {
    store: Arc<FeatureRequestStore>,
    settings: Option<Arc<SettingsHandle>>,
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
        Self {
            store,
            settings: toggles.map(SettingsHandle::new),
            sink,
            state: Mutex::default(),
        }
    }

    /// Return the current dispatcher status snapshot.
    pub fn status(&self) -> FeatureRequestDispatcherStatus {
        let enabled = self.settings.as_ref().is_none_or(|settings| {
            settings
                .reload()
                .is_ok_and(|s| s.auto_dispatch_feature_requests())
        });
        let st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        FeatureRequestDispatcherStatus {
            runtime: st.runtime.clone(),
            enabled,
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

    /// Run one bounded dispatch tick at `now_ms`.
    /// Picks at most one highest-priority `queued` item whose `depends_on` are all `done`
    /// and whose retry backoff has elapsed, transitions it atomically `queued -> dispatched`,
    /// invokes [`DispatchSink::dispatch`], and on transient error rolls it back to `queued`
    /// with bounded exponential retry backoff.
    pub fn tick(&self, now_ms: i64) -> Option<FeatureRequestRecord> {
        if let Some(settings) = &self.settings {
            let (runtime, error) = settings.evaluate_dispatch(now_ms);
            let mut st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let enabled = runtime.effective;
            if let Some(err) = error {
                st.last_error = Some(format!("toggle store unavailable: {err}"));
            }
            st.runtime = Some(runtime);
            if !enabled {
                st.last_tick_at = Some(now_ms);
                return None;
            }
        }

        if crate::estop::active(&self.store.state_dir) {
            self.record_error(crate::estop::BLOCKED, now_ms);
            return None;
        }

        let skip_ids: HashSet<String> = {
            let mut st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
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
                self.record_error(err.to_string(), now_ms);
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

        // A pause during persistence must roll back the claim without launching work.
        let dispatch = if crate::estop::active(&self.store.state_dir) {
            Err(crate::estop::BLOCKED.to_owned())
        } else {
            self.sink.dispatch(&claimed)
        };
        match dispatch {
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
                let rollback = self.store.update(
                    &claimed.id,
                    FeatureRequestPatch {
                        status: Some(FeatureRequestStatus::Queued),
                        ..FeatureRequestPatch::default()
                    },
                    now_ms,
                );
                let mut st = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let entry = st
                    .backoff_by_id
                    .entry(claimed.id)
                    .or_insert(RetryBackoffState {
                        attempts: 0,
                        next_retry_at_ms: now_ms,
                    });
                entry.attempts = entry.attempts.saturating_add(1);
                let delay_ms = retry_delay_ms(entry.attempts);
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
