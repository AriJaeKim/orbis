#![forbid(unsafe_code)]

//! Durable delegate cancel intent.
//!
//! The intent lives in the delegate's own store envelope, next to the run it
//! cancels. It is written under `thread_lock` before any process is signalled,
//! so a crash, a restart or a peer-owned child still ends `cancelled`.

use super::{
    model::{CancelIntent, DelegateRun, DelegateState, MAX_SUMMARY_BYTES, StoreError},
    store::ThreadStore,
};
use chrono::{DateTime, Utc};

impl ThreadStore {
    /// Record the intent to cancel `id`. The first request wins, and a terminal
    /// run is returned untouched. Any daemon sharing this store may call this,
    /// including one that does not own the child.
    pub(crate) fn request_delegate_cancel(
        &self,
        id: &str,
        reason: &str,
        now: DateTime<Utc>,
    ) -> Result<(DelegateRun, Option<CancelIntent>), StoreError> {
        if reason.len() > MAX_SUMMARY_BYTES {
            return Err(StoreError::InvalidInput("cancel reason exceeds maximum size".into()));
        }
        let _guard = self.thread_lock()?;
        let path = self.delegate_path(id)?;
        let mut stored = self.read_delegate_file(id, &path)?;
        if stored.delegate.state.is_terminal() || stored.cancel_intent.is_some() {
            return Ok((stored.delegate, stored.cancel_intent));
        }
        let intent = CancelIntent {
            cancel_requested_at: now.to_rfc3339(),
            reason: reason.to_owned(),
        };
        stored.cancel_intent = Some(intent.clone());
        self.write_stored(&path, &stored)?;
        Ok((stored.delegate, Some(intent)))
    }

    pub(crate) fn delegate_cancel_intent(&self, id: &str) -> Result<Option<CancelIntent>, StoreError> {
        Ok(self.read_delegate_file(id, &self.delegate_path(id)?)?.cancel_intent)
    }

    /// Non-terminal runs with a recorded intent, for the owner's honoring pass.
    pub(crate) fn pending_cancel_intents(&self) -> Result<Vec<(DelegateRun, CancelIntent)>, StoreError> {
        let mut pending = Vec::new();
        self.scan_delegates(
            || true,
            |row| {
                if !row.delegate.state.is_terminal()
                    && let Some(intent) = row.cancel_intent
                {
                    pending.push((row.delegate, intent));
                }
                true
            },
        )?;
        Ok(pending)
    }

    /// Recovery path: close an ownerless run as `cancelled` when its cancel was
    /// already requested, instead of resuming or failing it. The caller holds
    /// `thread_lock` and has checked that no live lease exists.
    pub(super) fn cancel_if_requested(
        &self,
        run: &mut DelegateRun,
        now: DateTime<Utc>,
    ) -> Result<bool, StoreError> {
        let Some(intent) = self.delegate_cancel_intent(&run.id)? else {
            return Ok(false);
        };
        run.state = DelegateState::Cancelled;
        run.summary = Some(intent.reason);
        run.updated_at = now.to_rfc3339();
        self.write_delegate(run, true)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::threads::{NewDelegate, NewThread};

    const PARENT: &str = "cancel-parent";

    fn store_with(label: &str, children: &[(&str, bool)]) -> (std::path::PathBuf, ThreadStore) {
        let root = crate::storage::tests::temp_root(label);
        let store = ThreadStore::open(&root).unwrap();
        let now = Utc::now();
        store.create_thread(NewThread {
            id: Some(PARENT.into()), title: "Parent".into(), provider: "codex".into(),
            model: "gpt-5.3-codex".into(), project_id: None,
        }, now).unwrap();
        for (id, resumable) in children {
            store.create_delegate(NewDelegate {
                id: Some((*id).into()), parent_thread_id: PARENT.into(), provider: "codex".into(),
                model: "gpt-5.3-codex".into(),
                worktree: resumable.then(|| root.to_string_lossy().into_owned()),
            }, now).unwrap();
            store.transition_delegate(id, DelegateState::Working, None, now).unwrap();
        }
        (root, store)
    }

    #[test]
    fn first_request_wins_and_survives_every_rewrite() {
        let (root, store) = store_with("cancel-intent-rewrite", &[("child", false)]);
        let now = Utc::now();
        let (run, first) = store.request_delegate_cancel("child", "stop now", now).unwrap();
        assert_eq!(run.state, DelegateState::Working);
        let first = first.unwrap();
        assert_eq!(first.reason, "stop now");
        let (_, second) = store.request_delegate_cancel("child", "other", now).unwrap();
        assert_eq!(second.unwrap(), first);
        // A terminal write from the owner keeps the recorded request.
        store.transition_delegate("child", DelegateState::Cancelled, Some("stop now".into()), now).unwrap();
        assert_eq!(store.delegate_cancel_intent("child").unwrap().unwrap(), first);
        assert!(store.pending_cancel_intents().unwrap().is_empty());
        // The run object itself is unchanged, so a binary without the field still parses it.
        let raw: serde_json::Value = serde_json::from_slice(
            &std::fs::read(root.join("sessions/delegates/child.json")).unwrap(),
        ).unwrap();
        assert_eq!(raw["cancel_intent"]["reason"], "stop now");
        assert!(raw["delegate"].get("cancel_intent").is_none());
        assert!(raw["delegate"].get("cancel_requested_at").is_none());
        // Terminal runs take no new intent.
        let (_, after) = store.request_delegate_cancel("child", "late", now).unwrap();
        assert_eq!(after.unwrap(), first);
    }

    #[test]
    fn terminal_run_without_intent_records_none() {
        let (_root, store) = store_with("cancel-intent-terminal", &[("done", false)]);
        let now = Utc::now();
        store.transition_delegate("done", DelegateState::Completed, None, now).unwrap();
        let (run, intent) = store.request_delegate_cancel("done", "late", now).unwrap();
        assert_eq!(run.state, DelegateState::Completed);
        assert!(intent.is_none());
        assert!(store.delegate_cancel_intent("done").unwrap().is_none());
    }

    #[test]
    fn restart_cancels_requested_runs_and_never_resumes_them() {
        let (root, store) = store_with(
            "cancel-intent-restart",
            &[("asked", true), ("plain", true), ("leased", true)],
        );
        let now = Utc::now();
        store.request_delegate_cancel("asked", "operator stop", now).unwrap();
        store.request_delegate_cancel("leased", "operator stop", now).unwrap();
        let lease = crate::storage::lock(&store.delegate_live_path("leased").unwrap()).unwrap().unwrap();
        let threads_before = store.list_threads().unwrap().len();

        let reopened = ThreadStore::open(&root).unwrap();
        reopened.reconcile_interrupted_runs(now).unwrap();

        let asked = reopened.get_delegate("asked").unwrap();
        assert_eq!(asked.state, DelegateState::Cancelled);
        assert_eq!(asked.summary.as_deref(), Some("operator stop"));
        assert!(asked.restart_continuation.is_none());
        assert!(reopened.delivery_pending("asked").unwrap());
        // Control: the same run without a request gets a continuation.
        assert!(reopened.get_delegate("plain").unwrap().restart_continuation.is_some());
        // Only the control created a recovery thread.
        assert_eq!(reopened.list_threads().unwrap().len(), threads_before + 1);
        // A live owner keeps its run. The request waits for that owner.
        assert_eq!(reopened.get_delegate("leased").unwrap().state, DelegateState::Working);
        assert_eq!(reopened.pending_cancel_intents().unwrap().len(), 1);
        drop(lease);
        reopened.reconcile_interrupted_runs(now).unwrap();
        assert_eq!(reopened.get_delegate("leased").unwrap().state, DelegateState::Cancelled);
        // A second pass changes nothing.
        reopened.reconcile_interrupted_runs(now).unwrap();
        assert_eq!(reopened.get_delegate("asked").unwrap(), asked);
    }

    #[test]
    fn envelope_without_the_field_still_reads() {
        let (root, store) = store_with("cancel-intent-legacy", &[("old", false)]);
        let raw = std::fs::read_to_string(root.join("sessions/delegates/old.json")).unwrap();
        assert!(!raw.contains("cancel_intent"));
        assert!(store.delegate_cancel_intent("old").unwrap().is_none());
    }
}
