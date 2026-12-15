use super::*;
use crate::threads::StoreError;

pub(super) enum Delivery {
    Duplicate,
    Saved,
    Pending(StoreError),
}

impl CoordinatedSink {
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
        *event = from_run(&run);
        let at = DateTime::parse_from_rfc3339(&run.updated_at)
            .map_err(|_| StoreError::Corrupt("invalid completion timestamp".into()))?
            .with_timezone(&Utc);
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
        let saved = self
            .inbox
            .complete_delegate(
                &run.parent_thread_id,
                &run.id,
                completion_payload(event, run.worktree.as_deref(), message_id.as_deref()),
                run.updated_at.clone(),
            )
            .map_err(StoreError::from)
            .and_then(|()| store.acknowledge_delivery(&run));
        Ok(match saved {
            Ok(()) => Delivery::Saved,
            Err(e) => Delivery::Pending(e),
        })
    }
}

fn from_run(run: &DelegateRun) -> CompletionEvent {
    CompletionEvent {
        run_id: run.id.clone(),
        parent_thread_id: run.parent_thread_id.clone(),
        provider: run.provider.clone(),
        model: run.model.clone(),
        state: run.state,
        summary: run.summary.clone(),
        emitted_at: run.updated_at.clone(),
    }
}

impl SessionService {
    pub(crate) fn recover_completions(&self) -> Result<(), StoreError> {
        let sink = self.coordinated_sink();
        let store = self
            .store
            .lock()
            .map_err(|_| StoreError::Corrupt("store poisoned".into()))?
            .clone();
        // Stream rather than accumulating historical outputs in memory.
        let mut failure = None;
        store.pending_completions(|run| {
            let mut event = from_run(&run);
            match sink.deliver(&mut event) {
                Ok(Delivery::Saved) => sink.remember(event),
                Ok(Delivery::Duplicate) => {}
                Ok(Delivery::Pending(e)) | Err(e) => failure = Some(e),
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
