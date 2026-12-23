use super::{
    AgentRunner, CompletionEvent, CompletionSink, DelegateLogPage, DelegateWorktrees, LogCursor,
    OutputChunk, PermissionMode, ServiceError, completion_message, completion_payload,
};
use crate::context_policy::ContextPolicy;
use crate::threads::{
    DelegateRun, DelegateState, MAX_MESSAGE_CONTENT_BYTES, NewMessage, NewThread, ThreadMessage,
    ThreadPatch, ThreadRecord, ThreadStore,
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
mod dispatch;
mod delivery;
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
    HandedOver { pred: &'a str, next: &'a str },
    Delivered(&'a str),
}

impl CompletionSink for CoordinatedSink {
    fn intentional_exits_enabled(&self) -> bool {
        let dir = self.store.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
            .state_dir().to_owned();
        crate::toggles::ToggleStore::new(dir).load()
            .map_or(true, |t| t.safety_guardrails.mutation_and_drift_canaries)
    }

    fn launch_guard(&self, request: &super::RunRequest) -> std::io::Result<Option<super::LaunchGuard>> {
        self.guard_launch(
            &request.run_id, &request.parent_thread_id, request.provider.as_str(), request.permission_mode,
        ).map(Some).map_err(std::io::Error::other)
    }

    fn relaunch_guard(
        &self, id: &str, request: &super::RunRequest,
    ) -> std::io::Result<Option<super::LaunchGuard>> {
        self.guard_relaunch(
            id, &request.parent_thread_id, request.provider.as_str(), request.permission_mode,
        ).map(Some).map_err(std::io::Error::other)
    }

    fn worker_launching(&self, id: &str) -> std::io::Result<()> {
        if id.starts_with("refill-BL-") {
            let dir = self.store.lock().map_err(|_| std::io::Error::other("store poisoned"))?
                .state_dir().to_owned();
            crate::backlog::begin_refill_launch(&dir, id)?;
        }
        Ok(())
    }

    fn worker_started(&self, id: &str, pid: u32) -> std::io::Result<()> {
        if id.starts_with("refill-BL-") {
            let dir = self.store.lock().map_err(|_| std::io::Error::other("store poisoned"))?
                .state_dir().to_owned();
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

impl SessionService {
    pub fn new(store: ThreadStore, runner: Arc<dyn AgentRunner>) -> Self {
        Self::with_optional_runner(store, Some(runner))
    }

    /// Create a [`SessionService`] without a configured [`AgentRunner`].
    ///
    /// Thread endpoints stay operational while delegate creation fails closed with
    /// [`ServiceError::RunnerUnconfigured`] without persisting phantom runs.
    pub fn without_runner(store: ThreadStore) -> Self {
        Self::with_optional_runner(store, None)
    }

    /// Create a [`SessionService`] with an optional [`AgentRunner`].
    pub fn with_optional_runner(store: ThreadStore, runner: Option<Arc<dyn AgentRunner>>) -> Self {
        Self::for_daemon(store, runner, false, None)
    }

    /// `delivered` runs for every completion that reaches the wake inbox, including
    /// the completions recovered here, before this returns.
    pub(crate) fn for_daemon(
        store: ThreadStore,
        runner: Option<Arc<dyn AgentRunner>>,
        shared_state: bool,
        delivered: Option<DeliveryHook>,
    ) -> Self {
        let inbox = WakeInbox::open_for_role(store.state_dir(), shared_state).unwrap_or_else(|e| {
            eprintln!("completion outbox unavailable: {e}");
            WakeInbox::unavailable()
        });
        let (retry, requests) = delivery::RetryWorker::new();
        let mut service = Self {
            delegate_registry: crate::provider_ingest::CustomProviderStore::new(store.state_dir()),
            project_memory: crate::project_memory::Store::new(store.state_dir()),
            store: Arc::new(Mutex::new(store)),
            project_rules: None,
            loopback_executor: None,
            outages: None,
            prefix_gate: Default::default(),
            delegate_logs_enabled: false,
            verify_endpoint_enabled: false,
            runner,
            managed_policy_path: managed_policy_path(PolicyPlatform::current()),
            retries: Arc::default(),
            wakeups: Arc::new(Mutex::new(Vec::new())),
            subscribers: Arc::new(Mutex::new(Vec::new())),
            cancel_reasons: Arc::new(Mutex::new(HashMap::new())),
            cancel_scan: Mutex::default(),
            checkpoints: Arc::default(),
            relaunch_context: Mutex::default(),
            loopback_cancels: Arc::default(),
            inbox: Arc::new(inbox),
            delivered,
            retry,
            worktrees: None,
            pr_watcher: Default::default(),
            pr_watch_config: None,
            pr_watch_enabled: Default::default(),
            policy_host_home: None,
            admission: Default::default(),
        };
        let sink = service.coordinated_sink();
        service.retry.start(requests, sink);
        if let Err(e) = service.recover_completions() {
            eprintln!("completion recovery failed: {e}");
        }
        service
    }

    pub(crate) fn check_delegate_transport(&self, provider: &str) -> Result<(), ServiceError> {
        let runner = self.runner.as_ref().ok_or(ServiceError::RunnerUnconfigured)?;
        if let Ok(cli) = super::AgentProvider::parse(provider)
            && cli != super::AgentProvider::Bonsai
            && !runner.supports_program(cli.as_str())
        {
            return Err(ServiceError::Unavailable("delegate_program_disabled"));
        }
        Ok(())
    }

    /// Shared wake inbox receiving delegate completions and PR watch transitions.
    pub fn wake_inbox(&self) -> Arc<WakeInbox> {
        Arc::clone(&self.inbox)
    }

    /// Configure the worktree manager used for `isolation: "worktree"` delegates.
    pub fn set_worktree_provisioner(&mut self, worktrees: Option<Arc<dyn DelegateWorktrees>>) {
        self.worktrees = worktrees;
    }

    /// Attach the PR/CI watcher served under `/v1/prs`.
    pub fn set_pr_watcher(&mut self, watcher: Option<Arc<crate::pr_watch::PrWatcher>>) {
        *self.pr_watch_enabled.get_mut() = watcher.is_some();
        self.pr_watcher = watcher.map(Into::into).unwrap_or_default();
    }

    /// The configured PR/CI watcher, when enabled.
    pub fn pr_watcher(&self) -> Option<&Arc<crate::pr_watch::PrWatcher>> {
        if self.pr_watch_enabled.load(Ordering::Acquire) {
            self.pr_watcher.get()
        } else {
            None
        }
    }

    /// Keep a single watcher across off/on transitions, including any in-flight poll.
    pub(crate) fn prepare_pr_watcher(&self) -> std::io::Result<()> {
        if self.pr_watcher.get().is_none() {
            let dir = self
                .store
                .lock()
                .map_err(|_| std::io::Error::other("thread lock"))?
                .state_dir()
                .to_owned();
            let watcher = crate::pr_watch::PrWatcher::new(
                Arc::new(crate::pr_watch::GhCli::default()),
                self.wake_inbox(),
                Some(&dir),
            )?;
            let _ = self.pr_watcher.set(Arc::new(watcher));
        }
        Ok(())
    }

    pub(crate) fn delegate_log_page(
        &self,
        id: &str,
        cursor: Option<LogCursor>,
        max_bytes: usize,
    ) -> Result<DelegateLogPage, ServiceError> {
        self.get_delegate(id)?;
        let page = self
            .runner
            .as_ref()
            .map(|runner| runner.log_page(id, cursor, max_bytes))
            .transpose()
            .map_err(|code| ServiceError::InvalidInput(code.into()))?;
        Ok(page.flatten().unwrap_or(DelegateLogPage {
            logs: None,
            next_cursor: None,
            gap: false,
            gap_reason: None,
        }))
    }

    /// Register a wakeup listener that receives every delegate [`CompletionEvent`]
    /// and best-effort live [`OutputChunk`]s via a dedicated bounded non-blocking queue.
    pub fn subscribe(&self, sink: Arc<dyn CompletionSink>) {
        if let Ok(mut subs) = self.subscribers.lock() {
            subs.push(SubscriberSlot::new(sink));
        }
    }

    /// Total live [`OutputChunk`]s dropped across all subscribers due to
    /// backpressure (slow or blocking consumers) or worker unavailability.
    pub fn dropped_output_chunks(&self) -> u64 {
        self.subscribers
            .lock()
            .map(|subs| {
                subs.iter()
                    .map(|s| s.dropped_output_chunks.load(Ordering::Relaxed))
                    .sum()
            })
            .unwrap_or(0)
    }

    /// Return all recorded parent-thread wakeup completion events in emission order.
    pub fn wakeup_events(&self) -> Vec<CompletionEvent> {
        self.wakeups.lock().map(|g| g.clone()).unwrap_or_default()
    }

    /// Return recorded wakeup completion events targeting one parent thread.
    pub fn wakeups_for_thread(&self, parent_thread_id: &str) -> Vec<CompletionEvent> {
        self.wakeup_events()
            .into_iter()
            .filter(|e| e.parent_thread_id == parent_thread_id)
            .collect()
    }

    pub(super) fn coordinated_sink(&self) -> Arc<CoordinatedSink> {
        Arc::new(CoordinatedSink {
            managed_policy_path: self.managed_policy_path.clone(),
            store: self.store.clone(),
            retries: self.retries.clone(),
            wakeups: self.wakeups.clone(),
            subscribers: self.subscribers.clone(),
            cancel_reasons: self.cancel_reasons.clone(),
            inbox: self.inbox.clone(),
            retry: self.retry.sender(),
            delivered: self.delivered.clone(),
            checkpoints: self.checkpoints.clone(),
        })
    }

    pub fn list_threads(&self) -> Result<Vec<ThreadRecord>, ServiceError> {
        self.list_thread_page(None, None, None)
    }

    pub(crate) fn read_store(&self) -> Result<ThreadStore, ServiceError> {
        self.store
            .lock()
            .map(|store| store.clone())
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))
    }

    pub(crate) fn list_thread_page(
        &self,
        project: Option<&str>,
        archived: Option<bool>,
        limit: Option<usize>,
    ) -> Result<Vec<ThreadRecord>, ServiceError> {
        Ok(self.read_store()?.list_page(project, archived, limit)?)
    }

    pub fn list_threads_by_project(
        &self,
        project_id: &str,
        limit: Option<usize>,
    ) -> Result<Vec<ThreadRecord>, ServiceError> {
        Ok(self.read_store()?.list_by_project(project_id, limit)?)
    }

    /// Create a thread. Credentials in the title (often derived from the first
    /// prompt) are redacted before it is stored.
    pub fn create_thread(
        &self,
        input: NewThread,
        now: DateTime<Utc>,
    ) -> Result<ThreadRecord, ServiceError> {
        let input = redact_title(input);
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.create_thread(input, now)?)
    }

    /// Create a thread and, when `initial_message` is non-empty, write it as
    /// the first user message in the same atomic creation, so a thread created
    /// for a first prompt never exists without that prompt. Credentials in the
    /// message are redacted before it is stored.
    pub fn create_thread_with_initial_message(
        &self,
        input: NewThread,
        initial_message: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<ThreadRecord, ServiceError> {
        self.create_chat(input, initial_message, false, now)
    }

    pub(crate) fn create_chat(
        &self,
        input: NewThread,
        initial_message: Option<&str>,
        pending_title: bool,
        now: DateTime<Utc>,
    ) -> Result<ThreadRecord, ServiceError> {
        let input = redact_title(input);
        let redacted = initial_message.filter(|t| !t.trim().is_empty()).map(crate::harness_api::redact_text);
        let initial = redacted.as_deref().map(|text| {
            let bounded = crate::dynamic_rag::truncate_utf8_bytes(text, MAX_MESSAGE_CONTENT_BYTES);
            (bounded, bounded.len() != text.len())
        });
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.create_chat(input, initial, pending_title, now)?)
    }

    pub fn get_thread(&self, id: &str) -> Result<ThreadRecord, ServiceError> {
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.get_thread(id)?)
    }

    pub fn get_thread_tail_page(
        &self,
        id: &str,
        max_bytes: usize,
        before_id: Option<&str>,
    ) -> Result<crate::threads::ThreadTailPage, ServiceError> {
        self.thread_history(id, max_bytes, usize::MAX, before_id)
    }

    pub(crate) fn thread_history(
        &self, id: &str, max_bytes: usize, max_rows: usize, before_id: Option<&str>,
    ) -> Result<crate::threads::ThreadTailPage, ServiceError> {
        let store = self.store.lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.get_thread_tail_limited(id, max_bytes, max_rows, before_id)?)
    }

    pub(crate) fn thread_store(&self) -> Arc<Mutex<ThreadStore>> {
        Arc::clone(&self.store)
    }

    pub fn patch_thread(&self, id: &str, patch: ThreadPatch) -> Result<ThreadRecord, ServiceError> {
        if let Some(raw) = patch.permission_ceiling.as_deref() {
            let mode = PermissionMode::parse(raw)
                .map_err(|_| ServiceError::InvalidInput("invalid_permission_ceiling".into()))?;
            let policy = read_managed_policy_file(&self.managed_policy_path)
                .map_err(|_| ServiceError::Unavailable(crate::managed::UNAVAILABLE))?;
            if let Some(max_mode) = policy.and_then(|p| p.limits.max_runtime_mode)
                && mode.dispatch_modes().runtime_mode.is_above(Some(max_mode))
            {
                return Err(ServiceError::RuntimeModeCeiling);
            }
        }
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.patch_thread(id, patch)?)
    }

    pub fn delete_thread(&self, id: &str) -> Result<(), ServiceError> {
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.delete_thread(id)?)
    }

    pub fn append_message(
        &self,
        thread_id: &str,
        input: NewMessage,
        now: DateTime<Utc>,
    ) -> Result<(ThreadMessage, ThreadRecord), ServiceError> {
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.append_message(thread_id, input, now)?)
    }

    pub fn context_policy(&self) -> Result<ContextPolicy, ServiceError> {
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.context_policy()?)
    }

    pub fn with_policy_host_home(mut self, host_home: PathBuf) -> Self {
        self.policy_host_home = Some(host_home);
        self
    }

    pub fn set_context_policy(&self, policy: ContextPolicy) -> Result<ContextPolicy, ServiceError> {
        let (host_home, explicit_home) = match &self.policy_host_home {
            Some(home) => (Some(home.clone()), true),
            None => crate::context_policy::resolve_policy_write_host_home(),
        };
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.set_context_policy_checked(policy, host_home.as_deref(), explicit_home)?)
    }

    pub fn clear_with_handoff(
        &self,
        id: &str,
        expected_last_message_id: &str,
        summary: &str,
        now: DateTime<Utc>,
    ) -> Result<ThreadRecord, ServiceError> {
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.clear_with_handoff(id, expected_last_message_id, summary, now)?)
    }

    pub fn get_delegate(&self, id: &str) -> Result<DelegateRun, ServiceError> {
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.get_delegate(id)?)
    }

    pub(crate) fn refill_occupancy(&self, persisted: usize, own_permit: bool) -> Option<usize> {
        self.runner.as_ref()?.refill_occupancy(persisted, own_permit)
    }

    /// Each live native delegate consumes one heavy job slot.
    pub(crate) fn active_delegate_count(&self) -> Option<usize> {
        self.runner.as_ref()?.active_delegate_count()
    }

    /// Running delegates for the restart census; `None` when the runner cannot tell.
    pub(crate) fn drain_delegate_count(&self) -> Option<usize> {
        // A run that waits for its launch, a provider or an HTTP reply has no child to count.
        let waiting = self.loopback_cancels.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner).len();
        let Some(runner) = &self.runner else {
            return Some(waiting);
        };
        // A checkpoint handover has no live child between the two runs.
        let handover = usize::from(self.checkpoints.has_active_handover());
        Some(runner.active_delegate_count()?.max(handover).max(waiting))
    }

    pub(crate) fn set_relaunch_context(
        &self,
        providers: serde_json::Value,
        live: Option<crate::live_routes::LiveServices>,
        telemetry: Option<Arc<crate::resource_telemetry::ResourceTelemetry>>,
    ) {
        if let Ok(mut ctx) = self.relaunch_context.lock() {
            *ctx = RelaunchContext { providers, live, telemetry };
        }
    }

    pub(crate) fn has_live_or_unknown_delegates(&self) -> bool {
        self.checkpoints.has_active_handover()
            || self
                .runner
                .as_ref()
                .is_some_and(|r| r.active_delegate_count().is_none_or(|n| n > 0))
    }

    pub fn list_delegates(&self, limit: usize) -> Result<Vec<DelegateRun>, ServiceError> {
        let runs = self.read_store()?.latest_delegates(limit)?;
        Ok(Self::redact_delegates(runs))
    }

    pub(crate) fn list_peer_delegates(
        &self,
        limit: usize,
        owner: &str,
    ) -> Result<Vec<DelegateRun>, ServiceError> {
        let runs = self.read_store()?.latest_peer_delegates(limit, owner)?;
        Ok(Self::redact_delegates(runs))
    }

    fn redact_delegates(mut runs: Vec<DelegateRun>) -> Vec<DelegateRun> {
        for run in &mut runs {
            run.summary = run.summary.as_deref().map(crate::harness_api::redact_text);
        }
        runs
    }

    pub fn list_delegates_for_parent(
        &self,
        parent_thread_id: &str,
        limit: usize,
    ) -> Result<Vec<DelegateRun>, ServiceError> {
        let mut runs = self
            .read_store()?
            .latest_delegates_for_parent(parent_thread_id, limit)?;
        for run in &mut runs {
            run.summary = run.summary.as_deref().map(crate::harness_api::redact_text);
        }
        Ok(runs)
    }
}

/// Redact credentials in a new thread's title, the same way message bodies
/// are redacted, so a secret in a prompt cannot persist through the title.
fn redact_title(mut input: NewThread) -> NewThread {
    input.title = crate::harness_api::redact_text(&input.title);
    input
}

#[cfg(test)]
impl SessionService {
    pub(crate) fn test_launch_sink(&self) -> Arc<dyn CompletionSink> {
        self.coordinated_sink()
    }

    pub(crate) fn mark_cancelling(&self, id: &str) {
        self.cancel_reasons.lock().unwrap().insert(id.into(), "stop".into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thread(id: &str) -> NewThread {
        NewThread {
            id: Some(id.into()),
            title: "First".into(),
            provider: "bonsai".into(),
            model: "Auto".into(),
            project_id: None,
        }
    }

    #[test]
    fn initial_message_is_written_with_the_thread_redacted_and_bounded() {
        let root = crate::storage::tests::temp_root("fw-service-initial-message");
        let svc = SessionService::without_runner(ThreadStore::open(&root).unwrap());
        let now = Utc::now();
        let secret = ["sk-", "ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789"].concat();

        let seeded = svc.create_thread_with_initial_message(thread("thr_seeded"), Some(&format!("use {secret}")), now).unwrap();
        assert_eq!(seeded.messages.len(), 1);
        assert_eq!(seeded.messages[0].role, "user");
        assert!(seeded.messages[0].content.starts_with("use "));
        assert!(!seeded.messages[0].content.contains(&secret));
        assert_eq!(svc.get_thread("thr_seeded").unwrap().messages.len(), 1);

        let long = "x".repeat(MAX_MESSAGE_CONTENT_BYTES + 10);
        let bounded = svc.create_thread_with_initial_message(thread("thr_long"), Some(&long), now).unwrap();
        assert_eq!(bounded.messages[0].content.len(), MAX_MESSAGE_CONTENT_BYTES);
        assert!(bounded.messages[0].partial);

        let blank = svc.create_thread_with_initial_message(thread("thr_blank"), Some("   "), now).unwrap();
        assert!(blank.messages.is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn omitted_titles_follow_the_first_user_message_only() {
        let root = crate::storage::tests::temp_root("fw-service-placeholder");
        let svc = SessionService::without_runner(ThreadStore::open(&root).unwrap());
        let now = Utc::now();
        let empty = |id| NewThread { title: "Orbis thread 1".into(), ..thread(id) };
        let seeded = svc.create_chat(
            empty("seed"), Some(&"\u{754c}".repeat(100)), true, now,
        ).unwrap();
        assert_eq!(seeded.title, "\u{754c}".repeat(85));
        svc.create_chat(empty("later"), None, true, now).unwrap();
        let svc = SessionService::without_runner(ThreadStore::open(&root).unwrap());
        for content in ["First line\nmore", "Second"] {
            svc.append_message("later", NewMessage {
                id: None, role: "user".into(), content: content.into(),
                finish_reason: None, partial: false,
            }, now).unwrap();
            assert_eq!(svc.get_thread("later").unwrap().title, "First line");
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn caller_title_survives_first_user_message() {
        let root = crate::storage::tests::temp_root("fw-service-explicit-title");
        let svc = SessionService::without_runner(ThreadStore::open(&root).unwrap());
        let input = NewThread { title: "Fix login thread 2".into(), ..thread("explicit") };
        let record = svc.create_thread_with_initial_message(input, Some("First"), Utc::now()).unwrap();
        assert_eq!(record.title, "Fix login thread 2");
        assert_eq!(svc.get_thread("explicit").unwrap().title, record.title);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn patched_title_survives_first_user_message_and_reload() {
        let root = crate::storage::tests::temp_root("fw-service-patched-title");
        let svc = SessionService::without_runner(ThreadStore::open(&root).unwrap());
        let input = NewThread { title: "Orbis thread 1".into(), ..thread("patched") };
        svc.create_chat(input, None, true, Utc::now()).unwrap();
        svc.patch_thread("patched", ThreadPatch {
            title: Some("Review thread 3".into()), ..Default::default()
        }).unwrap();
        let (_, record) = svc.append_message("patched", NewMessage {
            id: None, role: "user".into(), content: "First".into(),
            finish_reason: None, partial: false,
        }, Utc::now()).unwrap();
        assert_eq!(record.title, "Review thread 3");
        let store = ThreadStore::open(&root).unwrap();
        assert_eq!(store.get_thread("patched").unwrap().title, record.title);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn secrets_in_a_new_thread_title_are_redacted() {
        let root = crate::storage::tests::temp_root("fw-service-title-redaction");
        let svc = SessionService::without_runner(ThreadStore::open(&root).unwrap());
        let now = Utc::now();
        let secret = ["sk-", "ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789"].concat();
        let titled = |id: &str| NewThread { title: format!("use {secret} please"), ..thread(id) };

        let plain = svc.create_thread(titled("thr_plain"), now).unwrap();
        let seeded = svc
            .create_thread_with_initial_message(titled("thr_seeded"), Some(&format!("use {secret}")), now)
            .unwrap();
        for record in [plain, seeded] {
            assert!(!record.title.contains(&secret), "{}", record.title);
            assert!(record.title.starts_with("use "), "{}", record.title);
            let stored = svc.get_thread(&record.id).unwrap();
            assert!(!stored.title.contains(&secret), "{}", stored.title);
        }
        let _ = std::fs::remove_dir_all(root);
    }
}
