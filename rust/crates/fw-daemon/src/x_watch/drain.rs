//! Background drain for pending `account_watch_item` wakes.
//!
//! `x_watch::outbox` commits new feed items into `WakeInbox` (`account-wake-events.json`).
//! Passive target threads (such as `link-investigation-triage`) never receive those wakes
//! until a turn runs on the thread. This drainer polls the canonical `WakeInbox`, acquires
//! the thread's prompt lock before re-checking pending items, and triggers a scheduled
//! console turn through `respond_api_prompt_with_lock` — preserving the thread's pinned
//! provider/model, enforcing fail-closed ML isolation, and only marking events applied after
//! confirmed delivery and reply persistence.
#![forbid(unsafe_code)]

use crate::{
    auto_policy::AutoPolicyStore,
    http::PromptDelegation,
    provider_eval::ProviderEvalStore,
    threads::{StoreError, ThreadStore},
    wake_inbox::{PendingAccountThread, WakeInbox},
    web_host_routes::{
        MAX_QUEUED_WAKE_NOTICES_PER_PROMPT, WebHostConfig, persisted_applied_wake_sequences,
        respond_api_prompt_with_lock,
    },
};
use chrono::{DateTime, Utc};
use fw_http_proto::Snapshot;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

/// How often the primary daemon loop checks `WakeInbox` for pending account watch wakes.
pub(crate) const DRAIN_TICK_INTERVAL: Duration = Duration::from_secs(15);
/// Strictly greater than `DRAIN_TICK_INTERVAL` so a busy head-of-line thread is skipped on
/// the next tick and idle threads behind it can drain without starvation.
const BUSY_BACKOFF_SECS: u64 = 30;
const TRANSIENT_BASE_BACKOFF_SECS: u64 = 30;
const BLOCKED_BASE_BACKOFF_SECS: u64 = 60;
const MAX_BACKOFF_SECS: u64 = 300;
const MAX_BACKOFF_SHIFT: u32 = 4;

#[derive(Debug, Clone, Copy)]
struct BackoffState {
    next_attempt: Instant,
    failures: u32,
}

#[derive(Default)]
struct DrainState {
    last_check: Option<Instant>,
    in_flight: HashSet<String>,
    backoff: HashMap<String, BackoffState>,
    last_claimed_seq: u64,
    last_claimed: HashMap<String, u64>,
}

/// RAII token that clears `thread_id` from `in_flight` even if a worker panics or exits early.
pub(crate) struct InFlightGuard {
    drainer: Arc<AccountWatchDrainer>,
    thread_id: String,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut state = self
            .drainer
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.in_flight.remove(&self.thread_id);
    }
}

/// Keep the daemon's session and admission services alive for the background turn.
pub(crate) struct DrainDelegation {
    pub sessions: Arc<crate::runner::SessionService>,
    pub live: Option<crate::live_routes::LiveServices>,
    pub telemetry: Option<Arc<crate::resource_telemetry::ResourceTelemetry>>,
}

/// Runtime snapshot and stores passed to a spawned background drain turn.
pub(crate) struct DrainContext {
    pub web: WebHostConfig,
    pub delegation: Option<DrainDelegation>,
    /// Holds the watch config. The thread store may live in another directory.
    pub fw_dir: Option<PathBuf>,
    pub auto_policy: Option<AutoPolicyStore>,
    pub provider_eval: Option<ProviderEvalStore>,
    pub status: Arc<Value>,
    pub providers: Value,
    pub now: DateTime<Utc>,
}

/// Outcome of one synchronous drain attempt for a single thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DrainOutcome {
    Delivered { remaining: usize },
    NothingPending,
    Busy,
    Blocked(String),
    Failed { status: u16, code: String },
}

/// Bounded, non-blocking background drainer owned by the primary daemon loop.
#[derive(Default)]
pub(crate) struct AccountWatchDrainer {
    state: Mutex<DrainState>,
}

impl AccountWatchDrainer {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Check whether `DRAIN_TICK_INTERVAL` has elapsed and claim the oldest eligible
    /// thread with pending `account_watch_item` wakes that passes `eligible`.
    pub(crate) fn try_claim_due_matching(
        self: &Arc<Self>,
        inbox: &WakeInbox,
        eligible: impl Fn(&str) -> bool,
    ) -> Option<(PendingAccountThread, InFlightGuard)> {
        self.try_claim_at_matching(inbox, Instant::now(), true, eligible)
    }

    #[cfg(test)]
    pub(crate) fn try_claim_at(
        self: &Arc<Self>,
        inbox: &WakeInbox,
        now: Instant,
        respect_interval: bool,
    ) -> Option<(PendingAccountThread, InFlightGuard)> {
        self.try_claim_at_matching(inbox, now, respect_interval, |_| true)
    }

    #[cfg(test)]
    pub(crate) fn is_state_unlocked(&self) -> bool {
        self.state.try_lock().is_ok()
    }

    pub(crate) fn try_claim_at_matching(
        self: &Arc<Self>,
        inbox: &WakeInbox,
        now: Instant,
        respect_interval: bool,
        eligible: impl Fn(&str) -> bool,
    ) -> Option<(PendingAccountThread, InFlightGuard)> {
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if respect_interval
                && state
                    .last_check
                    .is_some_and(|at| now.saturating_duration_since(at) < DRAIN_TICK_INTERVAL)
            {
                return None;
            }
            state.last_check = Some(now);
        }
        // Query WakeInbox and evaluate caller eligibility (which may lock `held_prompts`)
        // BEFORE acquiring `self.state`, keeping `drainer.state` a strict leaf lock so no
        // lock-order cycle can form with `held_prompts` or `ThreadStore`.
        let pending = inbox.pending_account_watch_threads();
        let active_threads: HashSet<String> = pending.iter().map(|t| t.thread_id.clone()).collect();
        let candidates: Vec<PendingAccountThread> = pending
            .into_iter()
            .filter(|entry| eligible(&entry.thread_id))
            .collect();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state
            .backoff
            .retain(|tid, _| active_threads.contains(tid.as_str()));
        state
            .last_claimed
            .retain(|tid, _| active_threads.contains(tid.as_str()));
        // Select least-recently-claimed eligible thread (breaking ties by oldest pending
        // sequence, then thread ID) so multiple continuously busy older threads cannot
        // oscillate and starve an idle thread behind them.
        let chosen = candidates
            .into_iter()
            .filter(|entry| {
                !state.in_flight.contains(&entry.thread_id)
                    && state
                        .backoff
                        .get(&entry.thread_id)
                        .is_none_or(|b| b.next_attempt <= now)
            })
            .min_by(|a, b| {
                let rank_a = state.last_claimed.get(&a.thread_id).copied().unwrap_or(0);
                let rank_b = state.last_claimed.get(&b.thread_id).copied().unwrap_or(0);
                rank_a
                    .cmp(&rank_b)
                    .then_with(|| a.first_sequence.cmp(&b.first_sequence))
                    .then_with(|| a.thread_id.cmp(&b.thread_id))
            })?;
        state.last_claimed_seq = state.last_claimed_seq.saturating_add(1);
        let claim_seq = state.last_claimed_seq;
        state
            .last_claimed
            .insert(chosen.thread_id.clone(), claim_seq);
        state.in_flight.insert(chosen.thread_id.clone());
        let guard = InFlightGuard {
            drainer: Arc::clone(self),
            thread_id: chosen.thread_id.clone(),
        };
        Some((chosen, guard))
    }

    /// Spawn one background worker thread to drain a claimed thread while holding the
    /// caller's console prompt slot guards.
    #[allow(
        clippy::too_many_arguments,
        reason = "the worker takes ownership of each guard and store"
    )]
    pub(crate) fn spawn_claimed<G: Send + 'static>(
        self: &Arc<Self>,
        thread_id: String,
        in_flight: InFlightGuard,
        slot_guards: G,
        store: Arc<Mutex<ThreadStore>>,
        inbox: Arc<WakeInbox>,
        ctx: DrainContext,
        gate: Option<crate::runtime::admission::AdmissionGate>,
    ) -> bool {
        if Self::estopped(&store) {
            return false;
        }
        let drainer = Arc::clone(self);
        thread::Builder::new()
            .name("fw-x-watch-drain".into())
            .spawn(move || {
                let _in_flight = in_flight;
                let _slot_guards = slot_guards;
                if let Some(gate) = &gate {
                    crate::runtime::interrupt::install(gate);
                }
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let outcome = drainer.drain_thread_sync(
                        &thread_id,
                        &store,
                        &inbox,
                        &ctx,
                        Instant::now(),
                    );
                    if let DrainOutcome::Blocked(code) = &outcome {
                        eprintln!(
                            "account watch wake drain blocked for thread {thread_id}: {code}"
                        );
                    } else if let DrainOutcome::Failed { status, code } = &outcome {
                        eprintln!(
                            "account watch wake drain retry scheduled for thread {thread_id} (HTTP {status}: {code})"
                        );
                    }
                }));
            })
            .is_ok()
    }

    fn estopped(store: &Mutex<ThreadStore>) -> bool {
        store
            .lock()
            .map_or(true, |guard| crate::estop::active(guard.state_dir()))
    }

    /// Acquire the thread's `.prompt.lock`, re-read pending `account_watch_item` wakes
    /// from disk, and deliver one bounded batch through the canonical prompt pipeline.
    pub(crate) fn drain_thread_sync(
        &self,
        thread_id: &str,
        store: &Arc<Mutex<ThreadStore>>,
        inbox: &Arc<WakeInbox>,
        ctx: &DrainContext,
        now_instant: Instant,
    ) -> DrainOutcome {
        let prompt_lock = match ctx.web.try_lock_thread_prompt_for_drain(store, thread_id) {
            Ok(Some(lock)) => lock,
            Ok(None) => {
                self.record_backoff(thread_id, now_instant, BUSY_BACKOFF_SECS, false);
                return DrainOutcome::Busy;
            }
            Err(()) => {
                self.record_backoff(thread_id, now_instant, TRANSIENT_BASE_BACKOFF_SECS, true);
                return DrainOutcome::Failed {
                    status: 503,
                    code: "threads_unavailable".into(),
                };
            }
        };
        // Re-check disk while holding the thread's prompt lock so an interactive turn
        // or peer daemon that already consumed these wakes never triggers a spurious turn.
        let mut pending = match inbox.pending_account_watch_for_thread_fresh(thread_id) {
            Ok(events) => events,
            Err(_) => {
                self.record_backoff(thread_id, now_instant, TRANSIENT_BASE_BACKOFF_SECS, true);
                return DrainOutcome::Failed {
                    status: 503,
                    code: "account_wake_refresh_failed".into(),
                };
            }
        };
        if pending.is_empty() {
            self.clear_backoff(thread_id);
            return DrainOutcome::NothingPending;
        }
        // Reconcile the crash window between durable assistant reply persistence and
        // `account-wake-events.json` acknowledgement before dispatching any turn.
        // Release the `ThreadStore` guard strictly BEFORE acquiring `self.state` for
        // backoff recording (acyclic lock order: `drainer.state` is always a leaf lock).
        let thread_read = store
            .lock()
            .map_err(|_| (503_u16, "threads_unavailable"))
            .and_then(|guard| match guard.get_thread(thread_id) {
                Ok(thread) => Ok(Some(persisted_applied_wake_sequences(&thread))),
                Err(StoreError::NotFound(_)) => Ok(None),
                Err(_) => Err((500_u16, "thread_read_failed")),
            });
        let recorded_wakes = match thread_read {
            Ok(recorded) => recorded,
            Err((status, code)) => {
                self.record_backoff(thread_id, now_instant, TRANSIENT_BASE_BACKOFF_SECS, true);
                return DrainOutcome::Failed {
                    status,
                    code: code.into(),
                };
            }
        };
        if let Some(recorded) = recorded_wakes {
            let already_consumed: HashSet<u64> = pending
                .iter()
                .map(|ev| ev.sequence)
                .filter(|seq| recorded.contains(seq))
                .collect();
            if !already_consumed.is_empty() {
                inbox.mark_applied_to_prompt(&already_consumed);
                pending = match inbox.pending_account_watch_for_thread_fresh(thread_id) {
                    Ok(events) => events,
                    Err(_) => {
                        self.record_backoff(
                            thread_id,
                            now_instant,
                            TRANSIENT_BASE_BACKOFF_SECS,
                            true,
                        );
                        return DrainOutcome::Failed {
                            status: 503,
                            code: "account_wake_refresh_failed".into(),
                        };
                    }
                };
                if pending
                    .iter()
                    .any(|ev| already_consumed.contains(&ev.sequence))
                {
                    self.record_backoff(thread_id, now_instant, TRANSIENT_BASE_BACKOFF_SECS, true);
                    return DrainOutcome::Failed {
                        status: 500,
                        code: "account_wake_reconcile_failed".into(),
                    };
                }
                if pending.is_empty() {
                    self.clear_backoff(thread_id);
                    return DrainOutcome::NothingPending;
                }
            }
        }
        // Held threads still need the reply reconciliation above if an interactive
        // turn saved its receipt but could not acknowledge the sidecar.
        if inbox.account_dispatch(&pending[0]) == Some(crate::wake_inbox::AccountDispatch::AwaitingConfirmation) {
            self.record_backoff(thread_id, now_instant, BLOCKED_BASE_BACKOFF_SECS, true);
            return DrainOutcome::Blocked("auto_delegate_requires_confirmation".into());
        }
        let batch_len = pending.len().min(MAX_QUEUED_WAKE_NOTICES_PER_PROMPT);
        let first_seq = pending[0].sequence;
        let batch_last_seq = pending[batch_len - 1].sequence;
        let rules = super::triage::wake_rules(ctx.fw_dir.as_deref());
        let prompt = format!(
            "[Account watch wake] Triage {batch_len} queued post(s) from watched accounts (sequences {first_seq}..={batch_last_seq}).\n{rules}"
        );
        // Omit `provider` and `model` so `admit_thread` strictly inherits the thread's
        // persisted provider/model pin and enforces ML isolation before any write.
        let body = json!({
            "thread_id": thread_id,
            "prompt": prompt,
            "record_in_thread": true,
            // Posts link outside the workspace, whichever thread receives them.
            "rag_auto_inject": false,
            "ad_hoc": false,
        });
        let snap = Snapshot {
            status: &ctx.status,
            providers: &ctx.providers,
        };
        if Self::estopped(store) {
            return DrainOutcome::Blocked(crate::estop::BLOCKED.into());
        }
        let delegation = ctx.delegation.as_ref().map(|host| PromptDelegation {
            sessions: &host.sessions,
            live: host.live.as_ref(),
            telemetry: host.telemetry.as_deref(),
            // A watch is not an authenticated request to export work to a peer.
            balancer: None,
        });
        let response = respond_api_prompt_with_lock(
            body.to_string().as_bytes(),
            &snap,
            Some(&ctx.web),
            ctx.auto_policy.as_ref(),
            ctx.provider_eval.as_ref(),
            ctx.now,
            prompt_lock,
            &pending[..batch_len],
            delegation,
        );
        let completed_at = now_instant.max(Instant::now());
        if response.status == 200 {
            let after = match inbox.pending_account_watch_for_thread_fresh(thread_id) {
                Ok(events) => events,
                Err(_) => {
                    self.record_backoff(thread_id, completed_at, TRANSIENT_BASE_BACKOFF_SECS, true);
                    return DrainOutcome::Failed {
                        status: 503,
                        code: "account_wake_refresh_failed".into(),
                    };
                }
            };
            if !after.iter().any(|ev| ev.sequence == first_seq) {
                self.clear_backoff(thread_id);
                return DrainOutcome::Delivered {
                    remaining: after.len(),
                };
            }
            // Forward progress on `first_seq` did not persist (e.g. higher-priority wakes
            // filled all notice slots or the sidecar write failed); back off instead of spinning.
            self.record_backoff(thread_id, completed_at, TRANSIENT_BASE_BACKOFF_SECS, true);
            return DrainOutcome::Failed {
                status: 200,
                code: "account_wake_not_consumed".into(),
            };
        }
        let code = serde_json::from_slice::<Value>(&response.body)
            .ok()
            .and_then(|v| v["error"]["code"].as_str().map(str::to_owned))
            .unwrap_or_else(|| "drain_failed".to_owned());
        if response.status == 409 && code == "thread_prompt_already_running" {
            self.record_backoff(thread_id, completed_at, BUSY_BACKOFF_SECS, false);
            return DrainOutcome::Busy;
        }
        if matches!(
            (response.status, code.as_str()),
            (404, "thread_not_found")
                | (
                    409,
                    "thread_archived"
                        | "crash_loop_halted"
                        | "auto_delegate_requires_confirmation"
                        | "claude_ml_context_excluded"
                        | "ml_provider_excluded"
                )
        ) {
            self.record_backoff(thread_id, completed_at, BLOCKED_BASE_BACKOFF_SECS, true);
            return DrainOutcome::Blocked(code);
        }
        self.record_backoff(thread_id, completed_at, TRANSIENT_BASE_BACKOFF_SECS, true);
        DrainOutcome::Failed {
            status: response.status,
            code,
        }
    }

    fn clear_backoff(&self, thread_id: &str) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.backoff.remove(thread_id);
    }

    fn record_backoff(&self, thread_id: &str, now: Instant, base_secs: u64, exponential: bool) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let failures = if exponential {
            state
                .backoff
                .get(thread_id)
                .map_or(1, |prev| prev.failures.saturating_add(1))
        } else {
            1
        };
        let shift = failures.saturating_sub(1).min(MAX_BACKOFF_SHIFT);
        let delay_secs = base_secs
            .saturating_mul(1_u64 << shift)
            .min(MAX_BACKOFF_SECS);
        state.backoff.insert(
            thread_id.to_owned(),
            BackoffState {
                next_attempt: now + Duration::from_secs(delay_secs),
                failures,
            },
        );
    }
}
