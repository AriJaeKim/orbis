#![forbid(unsafe_code)]

//! Durable delegate cancel intent.
//!
//! The intent lives in the delegate's own store envelope, next to the run it
//! cancels. It is written under `thread_lock` before any process is signalled,
//! so a crash, a restart or a peer-owned child still ends `cancelled`.

use super::{
    model::{CancelIntent, DelegateRun, DelegateState, MAX_SUMMARY_BYTES, StoreError, StoredDelegate},
    store::ThreadStore,
    validation::validate_id,
};
use crate::{storage::verify_dir_no_reparse, subprocess_runner::carry_survivor_note};
use chrono::{DateTime, Utc};
use fw_contract::work::DelegateCheckpoint;
use std::{collections::BTreeSet, fs, time::SystemTime};

/// Runs to honor, then the ids of delegate files to read again on the next pass.
pub(crate) type PendingCancelScan = (Vec<(DelegateRun, CancelIntent)>, BTreeSet<String>);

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
        let loaded = self.read_delegate_file(id, &path)?;
        let pending_handover = self.is_pending_handover(&loaded.delegate)?;
        if (loaded.delegate.state.is_terminal() && !pending_handover)
            || loaded.cancel_intent.is_some()
        {
            return Ok((loaded.delegate, loaded.cancel_intent));
        }
        let intent = CancelIntent {
            cancel_requested_at: now.to_rfc3339(),
            reason: reason.to_owned(),
        };
        self.write_stored(
            &path,
            &StoredDelegate::from_run(&loaded.delegate, loaded.pending_delivery, Some(intent.clone())),
        )?;
        Ok((loaded.delegate, Some(intent)))
    }

    /// A `continued` run whose fresh child does not exist yet. Its task is still under way.
    pub(crate) fn is_pending_handover(&self, run: &DelegateRun) -> Result<bool, StoreError> {
        if run.state != DelegateState::Continued {
            return Ok(false);
        }
        let Some(next) = run.checkpoint.as_ref().and_then(|c| c.relaunched_as.as_deref()) else {
            return Ok(false);
        };
        Ok(!crate::storage::regular_exists_no_follow(&self.delegate_path(next)?)?)
    }

    pub(crate) fn delegate_cancel_intent(&self, id: &str) -> Result<Option<CancelIntent>, StoreError> {
        Ok(self.read_delegate_file(id, &self.delegate_path(id)?)?.cancel_intent)
    }

    /// Store how a checkpoint handover moved on, unless a cancel was requested first. The
    /// request is read under the lock that writes the outcome, so it cannot fall between
    /// the two: the run then ends `cancelled` with that reason instead of `next`.
    pub(crate) fn settle_handover(
        &self,
        id: &str,
        next: DelegateState,
        summary: String,
        checkpoint: DelegateCheckpoint,
        now: DateTime<Utc>,
    ) -> Result<DelegateRun, StoreError> {
        let _guard = self.thread_lock()?;
        let Some(intent) = self.delegate_cancel_intent(id)? else {
            return self.transition_locked(id, next, Some(summary), Some(checkpoint), now);
        };
        let summary = carry_survivor_note(&intent.reason, Some(&summary));
        let checkpoint = DelegateCheckpoint {
            relaunched_as: None,
            terminal_reason: None,
            ..checkpoint
        };
        self.transition_locked(id, DelegateState::Cancelled, Some(summary), Some(checkpoint), now)
    }

    /// Non-terminal runs with a recorded intent, for the owner's honoring pass.
    ///
    /// Recording an intent rewrites the delegate file, so only files modified at
    /// or after `since` and the ids in `retry` are read. `None` reads every file.
    /// A file that cannot be read is logged and skipped: it never hides another
    /// run's request. The id of a file that failed with an I/O error is returned
    /// so the caller retries it on the next pass, which lets a brief sharing or
    /// antivirus lock on Windows clear. A corrupt file is not retried.
    pub(crate) fn pending_cancel_intents(
        &self,
        since: Option<SystemTime>,
        retry: &BTreeSet<String>,
    ) -> Result<PendingCancelScan, StoreError> {
        verify_dir_no_reparse(&self.delegates_dir)?;
        let mut pending = Vec::new();
        let mut unreadable = BTreeSet::new();
        for entry in fs::read_dir(&self.delegates_dir)?.flatten() {
            let path = entry.path();
            let Some(id) = path.file_name().and_then(|name| name.to_str()).and_then(|name| name.strip_suffix(".json"))
            else {
                continue;
            };
            // An unreadable modification time counts as changed.
            let changed = since.is_none_or(|since| {
                entry.metadata().and_then(|meta| meta.modified()).map_or(true, |at| at >= since)
            });
            if !changed && !retry.contains(id) {
                continue;
            }
            if validate_id(id).is_err() {
                continue;
            }
            match self.read_delegate_file(id, &path) {
                Ok(row) => {
                    let pending_handover = if row.delegate.state == DelegateState::Continued
                        && let Some(next) = row
                            .delegate
                            .checkpoint
                            .as_ref()
                            .and_then(|c| c.relaunched_as.as_deref())
                    {
                        match self
                            .delegate_path(next)
                            .and_then(|p| Ok(!crate::storage::regular_exists_no_follow(&p)?))
                        {
                            Ok(missing) => missing,
                            Err(StoreError::Io(error)) => {
                                eprintln!(
                                    "cancel intent scan will retry handover {id}: {error}"
                                );
                                unreadable.insert(id.to_owned());
                                continue;
                            }
                            Err(_) => false,
                        }
                    } else {
                        false
                    };
                    if (!row.delegate.state.is_terminal() || pending_handover)
                        && let Some(intent) = row.cancel_intent
                    {
                        pending.push((row.delegate, intent));
                    }
                }
                Err(StoreError::Io(error)) => {
                    eprintln!("cancel intent scan will retry delegate file {id}: {error}");
                    unreadable.insert(id.to_owned());
                }
                Err(error) => eprintln!("cancel intent scan skipped delegate file {id}: {error}"),
            }
        }
        Ok((pending, unreadable))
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
        assert!(store.pending_cancel_intents(None, &BTreeSet::new()).unwrap().0.is_empty());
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
        assert_eq!(reopened.pending_cancel_intents(None, &BTreeSet::new()).unwrap().0.len(), 1);
        drop(lease);
        reopened.reconcile_interrupted_runs(now).unwrap();
        assert_eq!(reopened.get_delegate("leased").unwrap().state, DelegateState::Cancelled);
        // A second pass changes nothing.
        reopened.reconcile_interrupted_runs(now).unwrap();
        assert_eq!(reopened.get_delegate("asked").unwrap(), asked);
    }

    #[test]
    fn scan_skips_corrupt_files_and_reads_only_changed_or_retried_ones() {
        let (root, store) = store_with("cancel-intent-scan", &[("asked", false), ("broken", false)]);
        let now = Utc::now();
        store.request_delegate_cancel("asked", "stop", now).unwrap();
        std::fs::write(root.join("sessions/delegates/broken.json"), b"{not json").unwrap();
        let ids = |since, retry: &[&str]| {
            let retry = retry.iter().map(|id| (*id).to_owned()).collect();
            let (found, unreadable) = store.pending_cancel_intents(since, &retry).unwrap();
            // A corrupt file is permanent, so it is never queued for a retry.
            assert!(unreadable.is_empty());
            found.into_iter().map(|(run, _)| run.id).collect::<Vec<_>>()
        };
        // The corrupt sibling does not hide the request.
        assert_eq!(ids(None, &[]), ["asked"]);
        // Nothing changed after this point, so nothing is read.
        let later = SystemTime::now() + std::time::Duration::from_secs(3600);
        assert!(ids(Some(later), &[]).is_empty());
        // A carried-over id is read again whatever its age.
        assert_eq!(ids(Some(later), &["asked", "broken"]), ["asked"]);
    }

    #[test]
    fn envelope_without_the_field_still_reads() {
        let (root, store) = store_with("cancel-intent-legacy", &[("old", false)]);
        let raw = std::fs::read_to_string(root.join("sessions/delegates/old.json")).unwrap();
        assert!(!raw.contains("cancel_intent"));
        assert!(store.delegate_cancel_intent("old").unwrap().is_none());
    }
}
