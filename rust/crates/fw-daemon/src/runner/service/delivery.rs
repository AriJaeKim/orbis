use super::*;
use crate::threads::StoreError;
use fw_core::child_checkpoint::MAX_CHILD_CHECKPOINT_RELAUNCHES;

pub(super) enum Delivery {
    Duplicate,
    Saved,
    Pending(StoreError),
}

#[derive(Default)]
pub(super) struct Retries {
    failed: HashMap<String, (CompletionEvent, Option<String>)>,
    notified: std::collections::HashSet<String>,
}

impl CoordinatedSink {
    pub(super) fn attempt(
        &self,
        mut event: CompletionEvent,
        reply: Option<&str>,
    ) -> Result<(), StoreError> {
        // Serialize the delivery decision with notification bookkeeping, never callbacks.
        let mut retries = self
            .retries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let id = event.run_id.clone();
        let result = self.deliver(&mut event);
        let prior = retries.failed.remove(&id);
        let reply = prior.as_ref().and_then(|(_, r)| r.as_deref()).or(reply);
        let (notify, outcome) = match result {
            Ok(Delivery::Saved) => {
                self.remember(event.clone());
                (!retries.notified.remove(&id), Ok(()))
            }
            Ok(Delivery::Duplicate) => {
                retries.notified.remove(&id);
                return Ok(());
            }
            Ok(Delivery::Pending(e)) => (retries.notified.insert(id), Err(e)),
            Err(e) => {
                if !matches!(
                    e,
                    StoreError::InvalidInput(_) | StoreError::InvalidTransition { .. }
                ) {
                    retries.failed.insert(id, (event, reply.map(str::to_owned)));
                }
                return Err(e);
            }
        };
        drop(retries);
        if !notify {
            return outcome;
        }
        let slots = self
            .subscribers
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        for slot in slots {
            slot.sink.emit_with_reply(event.clone(), reply);
        }
        outcome
    }

    /// Persist terminal state + pending bit before either delivery. The parent
    /// and inbox each have stable identities across both crash boundaries.
    pub(super) fn deliver(&self, event: &mut CompletionEvent) -> Result<Delivery, StoreError> {
        let store = self
            .store
            .lock()
            .map_err(|_| StoreError::Corrupt("store poisoned".into()))?;
        let mut run = store.get_delegate(&event.run_id)?;
        if !event.state.is_terminal() || run.parent_thread_id != event.parent_thread_id {
            return Err(StoreError::InvalidInput("invalid completion".into()));
        }
        if !run.state.is_terminal() {
            let at = DateTime::parse_from_rfc3339(&event.emitted_at)
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());
            run = store.transition_delegate(&run.id, event.state, event.summary.clone(), at)?;
        }
        if !store.delivery_pending(&run.id)? {
            return Ok(Delivery::Duplicate);
        }
        // Before the parent hears about the run, so it is never sent a path that is gone.
        run = checkpoint::retire(&store, run);
        *event = from_run(&run);
        let at = DateTime::parse_from_rfc3339(&run.updated_at)
            .map_err(|_| StoreError::Corrupt("invalid completion timestamp".into()))?
            .with_timezone(&Utc);
        if run.state.succeeded() {
            let _ = store.registry.record_completion(&run.provider, &run.model, None, at);
        }
        let id = blake3::hash(run.id.as_bytes()).to_hex().to_string();
        let content = completion_message(event, run.worktree.as_deref());
        let message_id = match store.append_message(
            &run.parent_thread_id,
            NewMessage {
                id: Some(id.clone()),
                role: "delegate".into(),
                content: content.clone(),
                finish_reason: Some(format!("delegate_{}", run.state)),
                partial: false,
            },
            at,
        ) {
            Ok(_) => Some(id),
            Err(StoreError::AlreadyExists(_))
                if store
                    .get_thread(&run.parent_thread_id)?
                    .messages
                    .iter()
                    .any(|m| m.id == id && m.role == "delegate" && m.content == content) =>
            {
                Some(id)
            }
            Err(StoreError::NotFound(_)) => None,
            Err(e) => return Err(e),
        };
        let mut payload =
            completion_payload(event, run.worktree.as_deref(), message_id.as_deref());
        if let Some(checkpoint) = &run.checkpoint {
            payload["checkpoint"] = serde_json::json!(checkpoint);
        }
        let saved = self
            .inbox
            .complete_delegate(
                &run.parent_thread_id,
                &run.id,
                payload,
                run.updated_at.clone(),
            )
            .map_err(StoreError::from)
            .and_then(|()| {
                // The inbox lock is released here. The hook's journal write runs
                // under the thread store lock only: store, then journal.
                if let Some(hook) = &self.delivered {
                    for (pred, next) in &handovers(&store, &run) {
                        hook(ChildEvent::HandedOver { pred, next });
                    }
                    hook(ChildEvent::Delivered(&run.id));
                }
                store.acknowledge_delivery(&run)
            });
        Ok(match saved {
            Ok(()) => Delivery::Saved,
            Err(e) => Delivery::Pending(e),
        })
    }
}

/// The replacement links of this run's chain, oldest first. A fresh child can finish before
/// the run it replaced is delivered, so its own delivery repeats the earlier links.
fn handovers(store: &ThreadStore, run: &DelegateRun) -> Vec<(String, String)> {
    let mut links = Vec::new();
    let mut current = run.clone();
    for _ in 0..MAX_CHILD_CHECKPOINT_RELAUNCHES {
        let Some(pred) = current.checkpoint.as_ref().and_then(|c| c.continued_from.clone()) else {
            break;
        };
        links.push((pred.clone(), current.id.clone()));
        match store.get_delegate(&pred) {
            Ok(run) => current = run,
            Err(_) => break,
        }
    }
    links.reverse();
    let next = run.checkpoint.as_ref().and_then(|c| c.relaunched_as.clone());
    if let (DelegateState::Continued, Some(next)) = (run.state, next) {
        links.push((run.id.clone(), next));
    }
    links
}

pub(super) fn from_run(run: &DelegateRun) -> CompletionEvent {
    CompletionEvent {
        run_id: run.id.clone(),
        parent_thread_id: run.parent_thread_id.clone(),
        provider: run.provider.clone(),
        model: run.model.clone(),
        state: run.state,
        summary: run.summary.clone(),
        emitted_at: run.updated_at.clone(),
        survivors: None,
    }
}

impl SessionService {
    pub(crate) fn recover_completions(&self) -> Result<(), StoreError> {
        let sink = self.coordinated_sink();
        sink.recover().inspect_err(|_| sink.request_retry())
    }
}

impl CoordinatedSink {
    pub(super) fn request_retry(&self) {
        if let Some(tx) = self.retry.upgrade() {
            // One queued scan covers every failure, including failures during a scan.
            let _ = tx.try_send(());
        }
    }

    fn recover(&self) -> Result<(), StoreError> {
        let store = self
            .store
            .lock()
            .map_err(|_| StoreError::Corrupt("store poisoned".into()))?
            .clone();
        // Stream rather than accumulating historical outputs in memory.
        let mut failure = None;
        let failed: Vec<_> = self
            .retries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .failed
            .values()
            .map(|(event, _)| event.clone())
            .collect();
        for event in failed {
            if let Err(e) = self.attempt(event, None) {
                failure = Some(e);
            }
        }
        store.pending_completions(|run| match self.recoverable(run) {
            Ok(Some(run)) => {
                if let Err(e) = self.attempt(from_run(&run), None) {
                    failure = Some(e);
                }
            }
            Ok(None) => {}
            Err(e) => {
                failure = Some(e);
            }
        })?;
        failure.map_or(Ok(()), Err)
    }
}

impl CoordinatedSink {
    pub(super) fn remember(&self, event: CompletionEvent) {
        if let Ok(mut queue) = self.wakeups.lock() {
            if queue.len() >= crate::wake_inbox::MAX_INBOX_EVENTS {
                queue.remove(0);
            }
            queue.push(event);
        }
    }
}

use std::time::{Duration, Instant};

const FIRST_RETRY: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(60);

pub(super) struct RetryWorker {
    tx: Option<Arc<SyncSender<()>>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl RetryWorker {
    pub(super) fn new() -> (Self, mpsc::Receiver<()>) {
        let (tx, rx) = mpsc::sync_channel(1);
        (
            Self {
                tx: Some(Arc::new(tx)),
                handle: None,
            },
            rx,
        )
    }

    pub(super) fn sender(&self) -> std::sync::Weak<SyncSender<()>> {
        Arc::downgrade(self.tx.as_ref().expect("sender lives until drop"))
    }

    pub(super) fn start(&mut self, rx: mpsc::Receiver<()>, sink: Arc<CoordinatedSink>) {
        self.handle = thread::Builder::new()
            .name("fw-completion-retry".into())
            .spawn(move || retry_loop(rx, FIRST_RETRY, MAX_BACKOFF, |_| sink.recover()))
            .map_err(|e| eprintln!("completion retry worker unavailable: {e}"))
            .ok();
    }
}

impl Drop for RetryWorker {
    fn drop(&mut self) {
        // Sinks only hold weak senders. Disconnect interrupts even the longest wait.
        self.tx.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn retry_loop(
    rx: mpsc::Receiver<()>,
    first: Duration,
    cap: Duration,
    mut recover: impl FnMut(Duration) -> Result<(), StoreError>,
) {
    while rx.recv().is_ok() {
        let mut delay = first;
        loop {
            // Coalesce failures without extending or shortening the current deadline.
            let deadline = Instant::now() + delay;
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                match rx.recv_timeout(remaining) {
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    Err(mpsc::RecvTimeoutError::Timeout) => break,
                    Ok(()) if remaining.is_zero() => break,
                    Ok(()) => {}
                }
            }
            match recover(delay) {
                Ok(()) => break,
                Err(e) => {
                    delay = (delay * 2).min(cap);
                    eprintln!("completion recovery failed: {e}, retry in {delay:?}");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::{StartDelegateRequest, StubAgentRunner};
    use crate::storage::tests::temp_root;
    use std::fs;

    fn running(label: &str) -> (PathBuf, ThreadStore, SessionService, Arc<StubAgentRunner>) {
        let dir = temp_root(label);
        let store = ThreadStore::open(&dir).unwrap();
        let stub = Arc::new(StubAgentRunner::new());
        let svc = SessionService::new(store.clone(), stub.clone());
        svc.create_thread(
            NewThread {
                id: Some("parent".into()),
                title: "Parent".into(),
                provider: "codex".into(),
                model: "gpt-5.3-codex".into(),
                project_id: None,
            },
            Utc::now(),
        )
        .unwrap();
        svc.create_delegate(
            StartDelegateRequest {
                id: Some("delivery".into()),
                parent_thread_id: "parent".into(),
                provider: "codex".into(),
                model: "gpt-5.3-codex".into(),
                prompt: "Run tests".into(),
                ..Default::default()
            },
            Utc::now(),
        )
        .unwrap();
        (dir, store, svc, stub)
    }

    #[test]
    fn failed_transition_replays_and_notifies_once() {
        let (dir, store, svc, stub) = running("retry-transition");
        let recorder = Arc::new(crate::runner::RecordingSink::new());
        svc.subscribe(recorder.clone());
        let path = dir.join("sessions/delegates/delivery.json");
        let backup = dir.join("saved.json");
        fs::rename(&path, &backup).unwrap();
        stub.finish_success("delivery", "done").unwrap();
        assert!(recorder.events().is_empty());
        fs::rename(backup, path).unwrap();
        svc.recover_completions().unwrap();
        svc.recover_completions().unwrap();
        assert!(store.get_delegate("delivery").unwrap().state.is_terminal());
        let rows = store.registry.list().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].model_id, "gpt-5.3-codex");
        assert_eq!(rows[0].probe_status, crate::model_registry::Status::Observed);
        assert_eq!(rows[0].efficiency_profile.sample_count, 0);
        assert_eq!(recorder.events().len(), 1);
        assert_once(&svc);
    }

    #[test]
    fn pending_delivery_notifies_only_once_across_recovery() {
        let (dir, _, svc, stub) = running("pending-notify");
        let recorder = Arc::new(crate::runner::RecordingSink::new());
        svc.subscribe(recorder.clone());
        fs::write(dir.join("completion-outbox.json"), "bad").unwrap();
        stub.finish_success("delivery", "done").unwrap();
        assert_eq!(recorder.events().len(), 1);
        repair(&dir);
        svc.recover_completions().unwrap();
        assert_eq!(recorder.events().len(), 1);
        assert_once(&svc);
    }

    fn failed_delivery(label: &str) -> (PathBuf, ThreadStore, SessionService) {
        let (dir, store, svc, stub) = running(label);
        fs::write(dir.join("completion-outbox.json"), "bad").unwrap();
        stub.finish_success("delivery", "done").unwrap();
        assert!(store.delivery_pending("delivery").unwrap());
        assert_eq!(svc.wake_inbox().latest_sequence(), 0);
        (dir, store, svc)
    }

    fn repair(dir: &std::path::Path) {
        fs::rename(dir.join("completion-outbox.json"), dir.join("bad-outbox")).unwrap();
    }

    fn assert_once(svc: &SessionService) {
        assert_eq!(svc.wakeup_events().len(), 1);
        assert_eq!(svc.wake_inbox().latest_sequence(), 1);
        assert_eq!(
            svc.get_thread("parent")
                .unwrap()
                .messages
                .iter()
                .filter(|m| m.role == "delegate")
                .count(),
            1
        );
    }

    #[test]
    fn transient_failure_retries_without_restart_or_refill() {
        let (dir, store, svc) = failed_delivery("retry-live");
        repair(&dir);
        let deadline = Instant::now() + Duration::from_secs(10);
        while svc.wakeup_events().is_empty() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!store.delivery_pending("delivery").unwrap());
        svc.recover_completions().unwrap();
        assert_once(&svc);
    }

    #[test]
    fn concurrent_refill_and_retry_share_durable_identity() {
        let (dir, _, svc) = failed_delivery("retry-refill");
        repair(&dir);
        let sink = svc.coordinated_sink();
        let barrier = std::sync::Barrier::new(2);
        thread::scope(|scope| {
            scope.spawn(|| {
                barrier.wait();
                sink.recover().unwrap();
            });
            barrier.wait();
            svc.recover_completions().unwrap();
        });
        assert_once(&svc);
    }

    #[test]
    fn shutdown_leaves_pending_for_restart_and_replay_is_idempotent() {
        let (dir, store, svc) = failed_delivery("retry-restart");
        let retained = svc.coordinated_sink();
        drop(svc);
        assert!(retained.retry.upgrade().is_none());
        assert!(store.delivery_pending("delivery").unwrap());
        repair(&dir);
        let restarted = SessionService::without_runner(ThreadStore::open(&dir).unwrap());
        assert_once(&restarted);
        drop(restarted);
        let again = SessionService::without_runner(ThreadStore::open(&dir).unwrap());
        assert!(again.wakeup_events().is_empty());
        assert_eq!(again.wake_inbox().latest_sequence(), 1);
    }

    #[test]
    fn failures_back_off_to_cap_and_disconnect_interrupts_wait() {
        let (tx, rx) = mpsc::sync_channel(1);
        let (attempt, times) = mpsc::channel();
        let first = Duration::from_millis(20);
        let handle = thread::spawn(move || {
            retry_loop(rx, first, first * 2, |delay| {
                attempt.send((delay, Instant::now())).unwrap();
                Err(StoreError::Corrupt("transient".into()))
            })
        });
        let mut last = Instant::now();
        tx.send(()).unwrap();
        for minimum in [first, first * 2, first * 2] {
            let (delay, now) = times.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(delay, minimum);
            assert!(now.duration_since(last) >= minimum);
            last = now;
        }
        drop(tx);
        handle.join().unwrap();
        assert!(times.try_recv().is_err());
    }
}
