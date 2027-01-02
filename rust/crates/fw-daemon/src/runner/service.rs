use super::{
    AgentRunner, CompletionEvent, CompletionSink, DelegateLogPage, DelegateWorktrees, LogCursor,
    OutputChunk, PermissionMode, ServiceError, completion_message, completion_payload,
    new_chat::redact_title,
};
use crate::context_policy::ContextPolicy;
use crate::runner::PermissionModeExt;
use crate::threads::{
    DelegateRun, DelegateState, NewMessage, NewThread, ThreadMessage, ThreadPatch, ThreadRecord,
    ThreadStore,
};
use crate::wake_inbox::WakeInbox;
use chrono::{DateTime, Utc};
use fw_core::managed_policy::{PolicyPlatform, managed_policy_path, read_managed_policy_file};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

mod cancel_intent;
mod checkpoint;
mod delivery;
mod dispatch;
mod launch;
mod packet;

/// Per-subscriber bounded queue capacity for live [`OutputChunk`] fan-out.
/// Slow or permanently blocking subscribers drop excess chunks rather than
/// stalling other subscribers or piling up runner dispatch threads.
pub(super) const SUBSCRIBER_OUTPUT_QUEUE_CAPACITY: usize = 64;

#[derive(Clone)]
struct SubscriberSlot {
    sink: Arc<dyn CompletionSink>,
    output_tx: Option<SyncSender<OutputChunk>>,
    dropped_output_chunks: Arc<AtomicU64>,
}

impl SubscriberSlot {
    fn new(sink: Arc<dyn CompletionSink>) -> Self {
        let (output_tx, output_rx) =
            mpsc::sync_channel::<OutputChunk>(SUBSCRIBER_OUTPUT_QUEUE_CAPACITY);
        let worker_sink = Arc::clone(&sink);
        let spawned = thread::Builder::new()
            .name("fw-sub-output".into())
            .spawn(move || {
                for chunk in output_rx {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        worker_sink.emit_output(chunk);
                    }));
                }
            });
        let output_tx = spawned.ok().map(|_| output_tx);
        Self {
            sink,
            output_tx,
            dropped_output_chunks: Arc::new(AtomicU64::new(0)),
        }
    }

    fn try_send_output(&self, chunk: OutputChunk) {
        let Some(tx) = &self.output_tx else {
            self.dropped_output_chunks.fetch_add(1, Ordering::Relaxed);
            return;
        };
        if tx.try_send(chunk).is_err() {
            self.dropped_output_chunks.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub(super) struct CoordinatedSink {
    /// This launch belongs to a claim in this daemon's own backlog. A run id proves nothing:
    /// a linked computer runs work under the id its sender chose.
    owns_refill: bool,
    managed_policy_path: PathBuf,
    store: Arc<Mutex<ThreadStore>>,
    retries: Arc<Mutex<delivery::Retries>>,
    wakeups: Arc<Mutex<Vec<CompletionEvent>>>,
    subscribers: Arc<Mutex<Vec<SubscriberSlot>>>,
    cancel_reasons: Arc<Mutex<HashMap<String, String>>>,
    inbox: Arc<WakeInbox>,
    retry: std::sync::Weak<SyncSender<()>>,
    delivered: Option<DeliveryHook>,
    checkpoints: Arc<checkpoint::Checkpoints>,
}

/// Called with a delegate run id once its completion is in the parent's wake inbox,
/// after the inbox lock is released and while the thread store lock is held.
/// It must not take the thread store lock.
pub(crate) type DeliveryHook = Arc<dyn Fn(ChildEvent<'_>) + Send + Sync>;

/// What completion delivery tells the parent's journal about a child run.
pub(crate) enum ChildEvent<'a> {
    /// `next` carries on the task of `pred`. Sent before either delivery is recorded.
    HandedOver {
        pred: &'a str,
        next: &'a str,
    },
    Delivered(&'a str),
}

impl CompletionSink for CoordinatedSink {
    fn intentional_exits_enabled(&self) -> bool {
        let dir = self
            .store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .state_dir()
            .to_owned();
        crate::toggles::ToggleStore::new(dir)
            .load()
            .map_or(true, |t| t.safety_guardrails.mutation_and_drift_canaries)
    }

    fn launch_guard(
        &self,
        request: &super::RunRequest,
    ) -> std::io::Result<Option<super::LaunchGuard>> {
        self.guard_launch(
            &request.run_id,
            &request.parent_thread_id,
            request.provider.as_str(),
            request.permission_mode,
        )
        .map(Some)
        .map_err(std::io::Error::other)
    }

    fn relaunch_guard(
        &self,
        id: &str,
        request: &super::RunRequest,
    ) -> std::io::Result<Option<super::LaunchGuard>> {
        self.guard_relaunch(
            id,
            &request.parent_thread_id,
            request.provider.as_str(),
            request.permission_mode,
        )
        .map(Some)
        .map_err(std::io::Error::other)
    }

    fn worker_launching(&self, id: &str) -> std::io::Result<()> {
        if self.owns_refill {
            let dir = self
                .store
                .lock()
                .map_err(|_| std::io::Error::other("store poisoned"))?
                .state_dir()
                .to_owned();
            crate::backlog::begin_refill_launch(&dir, id)?;
        }
        Ok(())
    }

    fn worker_started(&self, id: &str, pid: u32) -> std::io::Result<()> {
        if self.owns_refill {
            let dir = self
                .store
                .lock()
                .map_err(|_| std::io::Error::other("store poisoned"))?
                .state_dir()
                .to_owned();
            crate::backlog::record_refill_worker(&dir, id, pid)?;
        }
        Ok(())
    }

    fn emit(&self, event: CompletionEvent) {
        self.emit_with_reply(event, None);
    }

    fn emit_with_reply(&self, mut event: CompletionEvent, reply: Option<&str>) {
        if event.state == DelegateState::Cancelled
            && let Ok(reasons) = self.cancel_reasons.lock()
            && let Some(reason) = reasons.get(&event.run_id).cloned()
        {
            event.summary = Some(crate::subprocess_runner::carry_survivor_note(
                &reason,
                event.summary.as_deref(),
            ));
        }
        if self.hand_over(&mut event) {
            return;
        }
        if let Err(e) = self.attempt(event, reply) {
            self.request_retry();
            eprintln!("completion pending retry: {e}");
        }
    }

    fn emit_output(&self, event: OutputChunk) {
        if let Some(service) = self.checkpoints.service_ref() {
            service.observe_checkpoint_output(&event);
        }
        let slots = self
            .subscribers
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default();
        for slot in slots {
            slot.try_send_output(event.clone());
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct RelaunchContext {
    pub(super) providers: serde_json::Value,
    pub(super) live: Option<crate::live_routes::LiveServices>,
    pub(super) telemetry: Option<Arc<crate::resource_telemetry::ResourceTelemetry>>,
}

/// Coordinates the persistent [`ThreadStore`], the active [`AgentRunner`], and
/// parent-thread wakeup [`CompletionEvent`] delivery.
pub struct SessionService {
    pub(crate) delegate_registry: crate::provider_ingest::CustomProviderStore,
    pub(crate) project_memory: crate::project_memory::Store,
    pub(crate) project_rules: Option<crate::project_rules::Source>,
    store: Arc<Mutex<ThreadStore>>,
    pub(crate) loopback_executor: Option<Arc<crate::web_host_routes::HarnessPromptExecutor>>,
    /// Outage budgets shared with held prompts. `None` unless recovery is on.
    pub(crate) outages: Option<Arc<crate::provider_outage::ProviderOutages>>,
    loopback_cancels: Arc<Mutex<HashMap<String, Arc<std::sync::atomic::AtomicBool>>>>,
    prefix_gate: super::prefix_gate::PrefixGate,
    pub(crate) delegate_logs_enabled: bool,
    pub(crate) verify_endpoint_enabled: bool,
    runner: Option<Arc<dyn AgentRunner>>,
    pub(crate) write_placement: Mutex<()>,
    /// Each staggered write launch holds one reference until runner registration.
    pending_writes: Arc<()>,
    pub(crate) managed_policy_path: PathBuf,
    retries: Arc<Mutex<delivery::Retries>>,
    wakeups: Arc<Mutex<Vec<CompletionEvent>>>,
    subscribers: Arc<Mutex<Vec<SubscriberSlot>>>,
    cancel_reasons: Arc<Mutex<HashMap<String, String>>>,
    cancel_scan: Mutex<cancel_intent::Scan>,
    checkpoints: Arc<checkpoint::Checkpoints>,
    relaunch_context: Mutex<RelaunchContext>,
    inbox: Arc<WakeInbox>,
    delivered: Option<DeliveryHook>,
    retry: delivery::RetryWorker,
    worktrees: Option<Arc<dyn DelegateWorktrees>>,
    pr_watcher: std::sync::OnceLock<Arc<crate::pr_watch::PrWatcher>>,
    pub(crate) pr_watch_config: Option<PathBuf>,
    pub(crate) pr_watch_enabled: std::sync::atomic::AtomicBool,
    policy_host_home: Option<PathBuf>,
    /// Open unless the daemon loop shares its restart gate.
    pub(crate) admission: crate::runtime::admission::AdmissionGate,
}

#[cfg(test)]
mod tests;

include!("service/sessions.rs");
