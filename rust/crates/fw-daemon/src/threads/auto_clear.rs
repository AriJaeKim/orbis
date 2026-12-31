//! Automatic clears move the model boundary without deleting the user's transcript.
//!
//! Commits follow a fail-closed 6-step transaction:
//! 1. Snapshot & redact state (`plan_clear`).
//! 2. Atomically persist dual `.json` + `.md` bookmarks (and optional custom `.md` mirror).
//! 3. Read back and verify schema + SHA-256 digests (`VerifiedBookmark`); abort on a canonical failure.
//! 4. Commit the handoff message + clear audit and increment generation.
//! 5. Record bookmark SHA, generation, and clear timestamp in `ThreadProfile` runtime state.
//! 6. Return `BookmarkRestoreBundle` for clean next-turn or API restore.
use super::{
    bookmark::{
        BookmarkInput, BookmarkRestoreBundle, BookmarkSource, BookmarkWriteTarget,
        default_bookmark_writer,
    },
    handoff::sanitize_handoff,
    profile::effective_policy,
    *,
};
use fw_hooks::handoff_snapshot::{self as snapshot, HandoffSnapshotOptions};
use serde_json::json;

const KIND: &str = "handoff_snapshot";

// A clean boundary is audited and recoverable like a snapshot, but contains no
// prior text and is never fed to the model or scheduled for bookmark restore.
pub(super) fn is_reset(text: &str) -> bool {
    text.strip_prefix(snapshot::MARKER) == Some("\nContext cleared.")
}

impl ThreadMessage {
    pub(crate) fn is_context_reset(&self) -> bool {
        self.is_handoff_snapshot() && is_reset(&self.content)
    }

    pub(crate) fn is_handoff_snapshot(&self) -> bool {
        self.kind.as_deref() == Some(KIND)
    }
}

pub(crate) struct PendingClear {
    pub(crate) defer_restore: bool,
    manual: bool,
    pub(crate) window_tokens: u64,
    pub(crate) user_turn: Option<ThreadMessage>,
    pub(crate) expected: Option<(u64, Box<crate::context_policy::ContextPolicy>)>,
    thread_id: String,
    created_at: String,
    tail: String,
    pub(crate) summary: String,
    pub(crate) at: DateTime<Utc>,
}

// Bind the audited message ID to this exact thread, transcript position and content.
// The audit stays compatible with existing clear events and path-safe 64-byte IDs.
fn snapshot_id(thread: &ThreadRecord, index: usize, text: &str) -> String {
    let mut hash = Sha256::new();
    for field in [
        &thread.id,
        &thread.created_at,
        &thread.messages[index - 1].id,
    ] {
        hash.update(field.as_bytes());
        hash.update([0]);
    }
    hash.update(text.as_bytes());
    format!("auto_{}", &hex::encode(hash.finalize())[..MAX_ID_LEN - 5])
}

impl ThreadRecord {
    pub(crate) fn reset_marker() -> String {
        format!("{}\nContext cleared.", snapshot::MARKER)
    }

    /// Check historical snapshots too, including clears before the active one.
    pub(crate) fn audited_snapshot(&self, index: usize) -> bool {
        let m = &self.messages[index];
        index > 0 && m.is_handoff_snapshot() && m.role == "assistant" && !m.partial
            && self.clear_events.iter().any(|event| {
                event.cleared_count == index && event.cleared_at == m.created_at
                    && event.handoff_message_id == m.id
            })
            && m.id == snapshot_id(self, index, &m.content)
    }

    pub(crate) fn verified_history(&self) -> Result<(&[ThreadMessage], bool), StoreError> {
        let (history, active) = self.history_from_boundary();
        let corrupt = || StoreError::Corrupt("missing or invalid context handoff".into());
        let latest = self
            .messages
            .iter()
            .rposition(ThreadMessage::is_handoff_snapshot);
        if let Some(event) = self.clear_events.last() {
            let first = history.first().ok_or_else(corrupt)?;
            if first.role != "assistant"
                || first.partial
                || sanitize_handoff(&first.content).is_err()
            {
                return Err(corrupt());
            }
            if event.handoff_message_id.starts_with("auto_") || latest.is_some() {
                let index = self.messages.len() - history.len();
                if index == 0
                    || latest != Some(index)
                    || index != event.cleared_count
                    || first.created_at != event.cleared_at
                    || !first.content.starts_with(snapshot::MARKER)
                    || first.id != snapshot_id(self, index, &first.content)
                {
                    return Err(corrupt());
                }
            }
        } else if latest.is_some() {
            return Err(corrupt());
        }
        Ok(Self::without_reset(history, active))
    }

    pub(crate) fn plan_clear(
        &self,
        assistant: &str,
        at: DateTime<Utc>,
    ) -> Result<PendingClear, StoreError> {
        self.boundary(Self::handoff_text(&self.id, &self.provider, assistant, at)?, at)
    }

    pub(crate) fn handoff_text(
        id: &str,
        provider: &str,
        assistant: &str,
        at: DateTime<Utc>,
    ) -> Result<String, StoreError> {
        // Redact the entire source before the hook truncates or quotes any excerpt.
        let safe = redact_portable(assistant, MAX_MESSAGE_CONTENT_BYTES)?;
        let safe = bookmark::escape_markers(&crate::harness_api::redact_text(&safe));
        if !safe
            .lines()
            .any(|line| !line.trim().is_empty() && line.trim() != fw_core::secrets::REDACTED)
        {
            return Err(StoreError::InvalidInput("no safe handoff content".into()));
        }
        let event = json!({"provider": provider, "session_id": id, "last_assistant_message": safe});
        let data = snapshot::build_snapshot(
            event.as_object().unwrap(),
            &HandoffSnapshotOptions {
                workspace_state: false,
                ..Default::default()
            },
            Default::default(),
            &[],
            Some(id),
            at.timestamp(),
        );
        let rendered = std::str::from_utf8(&data).map_err(io::Error::other)?;
        sanitize_handoff(&crate::harness_api::redact_text(rendered))
    }

    pub(crate) fn manual_clear(
        &self,
        reply: Option<&str>,
        at: DateTime<Utc>,
    ) -> Result<PendingClear, StoreError> {
        let mut plan = match reply {
            Some(text) => self.plan_clear(text, at)?,
            None => self.boundary(Self::reset_marker(), at)?,
        };
        plan.manual = true;
        Ok(plan)
    }

    fn boundary(&self, summary: String, at: DateTime<Utc>) -> Result<PendingClear, StoreError> {
        Ok(PendingClear {
            manual: false,
            defer_restore: false,
            window_tokens: crate::handoff_budget::DEFAULT_CONTEXT_WINDOW,
            user_turn: None,
            expected: None,
            thread_id: self.id.clone(),
            created_at: self.created_at.clone(),
            tail: self
                .messages
                .last()
                .ok_or(StoreError::HistoryChanged)?
                .id
                .clone(),
            summary,
            at,
        })
    }
}

impl ThreadStore {
    /// Only an intact, unaudited final snapshot can be an interrupted append. Never
    /// repair a recorded boundary or hide a bad earlier handoff. The caller holds
    /// the thread lock. Lower the committed count first so either crash state loads.
    pub(super) fn rollback_orphan_snapshot(
        &self,
        thread: &mut ThreadRecord,
        last_start: u64,
    ) -> Result<bool, StoreError> {
        let index = match thread.messages.as_slice() {
            [.., last] if last.is_handoff_snapshot() => thread.messages.len() - 1,
            [.., snapshot, user]
                if snapshot.is_handoff_snapshot()
                    && user.role == "user"
                    && snapshot.created_at == user.created_at =>
            {
                thread.messages.len() - 2
            }
            _ => return Ok(false),
        };
        let last = &thread.messages[index];
        if index == 0
            || last.role != "assistant"
            || last.partial
            || thread
                .clear_events
                .iter()
                .any(|e| e.handoff_message_id == last.id)
            || last.id != snapshot_id(thread, index, &last.content)
            || !last.content.starts_with(snapshot::MARKER)
        {
            return Ok(false);
        }
        let orphan = thread.messages.split_off(index);
        if thread.verified_history().is_err() {
            thread.messages.extend(orphan);
            return Ok(false);
        }
        thread
            .updated_at
            .clone_from(&thread.messages[index - 1].created_at);
        let (log, _) = self.open_message_log(
            &self.messages_path(&thread.id),
            fs::OpenOptions::new().write(true),
        )?;
        self.write_thread_metadata(thread)?;
        log.set_len(last_start)?;
        log.sync_all()?;
        Ok(true)
    }

    pub(crate) fn clear_blockers(
        &self,
        thread: &ThreadRecord,
        profile: &profile::ThreadProfile,
    ) -> (bool, bool) {
        let bindings = &profile.bindings;
        let dirty = || -> Option<bool> {
            let project = self
                .project_row(
                    bindings
                        .project_id
                        .as_deref()
                        .or(thread.project_id.as_deref()),
                )
                .ok()?;
            let Some(raw) = bindings
                .worktree_path
                .as_deref()
                .or(bindings.workspace_root.as_deref())
                .or_else(|| project.as_ref()?.get("workspace")?.as_str())
            else {
                // A conversation without a checkout has no working copy to inspect.
                return Some(false);
            };
            profile::validate_local_path(raw).ok()?;
            let root = Path::new(raw);
            crate::storage::verify_dir_no_reparse(root).ok()?;
            let status = crate::worktrees::handoff_git(
                root,
                &[
                    "--no-optional-locks",
                    "status",
                    "--porcelain=v1",
                    "--untracked-files=normal",
                ],
            )?;
            Some(!status.is_empty())
        };
        (dirty().unwrap_or(true), self.has_busy_delegates(thread))
    }

    pub(crate) fn has_busy_delegates(&self, thread: &ThreadRecord) -> bool {
        let idle = self.all_delegates(
            || true,
            |run| {
                run.parent_thread_id != thread.id
                    || run.state.is_terminal()
                        && !self.is_pending_handover(&run).unwrap_or(true)
            },
        );
        !matches!(idle, Ok(true))
    }

    /// Execute the 6-step fail-closed clear transaction.
    ///
    /// Never commits a context clear before dual `.json` + `.md`
    /// bookmark persistence and read-back digest verification succeed.
    pub(crate) fn commit_auto_clear(
        &self,
        plan: PendingClear,
    ) -> Result<BookmarkRestoreBundle, StoreError> {
        self.commit_auto_clear_with_writer(plan, |path, bytes| atomic(path, bytes, None))
    }

    fn commit_auto_clear_with_writer(
        &self,
        plan: PendingClear,
        publish: impl FnOnce(&Path, &[u8]) -> io::Result<()>,
    ) -> Result<BookmarkRestoreBundle, StoreError> {
        self.commit_auto_clear_with_writers(plan, default_bookmark_writer, publish)
    }

    pub(super) fn commit_auto_clear_with_writers(
        &self,
        plan: PendingClear,
        bookmark_writer: impl FnMut(BookmarkWriteTarget, &Path, &[u8]) -> io::Result<()>,
        publish: impl FnOnce(&Path, &[u8]) -> io::Result<()>,
    ) -> Result<BookmarkRestoreBundle, StoreError> {
        let id = &plan.thread_id;
        let key = ThreadKey::parse(id)?;
        let _lock = self.thread_lock()?;
        self.recover_v3_upgrade_locked()?;
        let path = self.thread_path(id)?;
        let thread = self.load_thread(id, &path)?;
        thread.verified_history()?;
        let profile = self.thread_profile(&key)?;
        let global = self.context_policy()?;
        if plan
            .expected
            .as_ref()
            .is_some_and(|(revision, policy)| *revision != profile.revision || **policy != global)
        {
            return Err(StoreError::HistoryChanged);
        }
        let effective = effective_policy(&global, Some(&profile));
        if (plan.expected.is_some() && self.clear_blockers(&thread, &profile) != (false, false))
            || thread.created_at != plan.created_at
            || thread.archived
            || thread.messages.last().is_none_or(|m| m.id != plan.tail)
            || (plan.manual && self.has_busy_delegates(&thread))
            || (!plan.manual && (!effective.effective_policy.auto_clear_enabled
                || !effective.effective_policy.auto_bookmark_enabled
                || !effective.effective_policy.auto_restore_enabled))
        {
            return Err(StoreError::HistoryChanged);
        }
        let count = thread.messages.len();
        let msg_id = snapshot_id(&thread, count, &plan.summary);
        let prior_count = thread.clear_events.len();
        let mut audit = thread.clear_events;
        audit.push(ThreadClearEvent {
            cleared_at: plan.at.to_rfc3339(),
            cleared_count: count,
            handoff_message_id: msg_id.clone(),
        });
        if audit.len() > MAX_CLEAR_EVENTS {
            audit.remove(0);
        }
        let bytes = self.serialize_clear_events(id, &audit)?;
        let audit_path = self.clear_events_path(id)?;
        // Steps 2-3. All fallible audit preparation precedes publication.
        let tx = self.stage_clear_bookmark(
            &key,
            prior_count,
            BookmarkInput::handoff(
                if plan.manual { BookmarkSource::Manual } else { BookmarkSource::AutoClear },
                &plan.summary,
                &msg_id,
            ),
            plan.at,
            bookmark_writer,
        )?;
        // Step 4. An append alone cannot commit the boundary.
        let manual_restore = plan.manual && !is_reset(&plan.summary);
        let recorded = plan.user_turn.is_some();
        let appended = self.append_batch_locked(
            id,
            ThreadMessage {
                id: msg_id.clone(),
                role: "assistant".into(),
                content: plan.summary,
                created_at: plan.at.to_rfc3339(),
                finish_reason: None,
                partial: false,
                kind: Some(KIND.into()),
                metadata: None,
            },
            plan.user_turn,
        );
        let (_, mut verified_thread) = match appended {
            Ok(value) => value,
            Err(e) if recorded => {
                tx.rollback()?;
                return Err(e);
            }
            Err(e) => return Err(tx.abort(self, &key, plan.at, e)),
        };
        let result = (|| {
            // append_message_locked already checked the exact persisted JSONL bytes.
            verified_thread.clear_events = audit;
            verified_thread.verified_history()?;
            publish(&audit_path, &bytes)?;
            if read(&audit_path, MAX_CLEAR_EVENTS_FILE_BYTES)? != bytes {
                return Err(StoreError::Corrupt(
                    "clear audit verification failed".into(),
                ));
            }
            Ok(())
        })();
        // An atomic rename can land even on error. Reconcile against the actual
        // audit now, or on the next access if storage is temporarily unavailable.
        if let Err(err) = result {
            match self.load_thread(id, &path) {
                Ok(recovered)
                    if recovered
                        .clear_events
                        .last()
                        .is_some_and(|e| e.handoff_message_id == msg_id) => {}
                Ok(_) => return Err(tx.abort(self, &key, plan.at, err)),
                Err(recovery) => {
                    // Unknown outcome: preserve the only possible restore point.
                    eprintln!(
                        "warning: deferred automatic clear recovery for thread {id}: {recovery}"
                    );
                    return Err(err);
                }
            }
        }

        // Manual restores commit the protected history immediately, without a provider turn.
        let restored = manual_restore
            || (plan.expected.is_some() && !plan.defer_restore);
        let verified = tx.finish(self, &key, plan.at, restored);
        if restored {
            Ok(verified.restore_bundle(
                Some(verified.bookmark.content_sha256.clone()),
                Some(plan.at.to_rfc3339()),
            ))
        } else {
            Ok(verified.restore_bundle(
                profile.runtime.last_restore_sha,
                profile.runtime.last_restore.map(|t| t.to_rfc3339()),
            ))
        }
    }
}

#[cfg(test)]
fn prepared_thread(root: &Path) -> (ThreadStore, ThreadRecord) {
    let store = ThreadStore::open(root).unwrap();
    let now = Utc::now();
    // Main Console is recovered eagerly by open(), before any tail read.
    let id = "thr_auto_clear";
    super::tests::new_thread(&store, id);
    store
        .set_context_policy(crate::context_policy::ContextPolicy {
            auto_clear_enabled: true,
            ..Default::default()
        })
        .unwrap();
    let (_, before) = store
        .append_message(
            id,
            NewMessage {
                id: None,
                role: "assistant".into(),
                content: "still working".into(),
                finish_reason: None,
                partial: false,
            },
            now,
        )
        .unwrap();
    (store, before)
}

#[test]
fn context_policy_snapshot_write_failure_keeps_original_history() {
    let root = crate::storage::tests::temp_root("snapshot-full");
    let (mut store, before) = prepared_thread(&root);
    let id = &before.id;
    store.max_thread_log_bytes = fs::metadata(store.messages_path(id)).unwrap().len();
    let plan = before.plan_clear("still working", Utc::now()).unwrap();
    assert!(store.commit_auto_clear(plan).is_err());
    assert_eq!(store.get_thread(id).unwrap(), before);
    let key = ThreadKey::parse(id).unwrap();
    assert!(store.load_bookmark(&key).unwrap().is_none());
    assert!(
        store
            .thread_profile(&key)
            .unwrap()
            .runtime
            .last_clear_blocked_reason
            .is_some()
    );
}

#[test]
fn failed_audit_rolls_back_and_interrupted_append_recovers_on_reopen() {
    let root = crate::storage::tests::temp_root("snapshot-orphan");
    let (store, before) = prepared_thread(&root);
    let id = &before.id;
    let log = store.messages_path(id);
    let metadata = store.thread_path(id).unwrap();
    let original = fs::read(&log).unwrap();
    let mut interrupted = None;
    let mut plan = before.plan_clear("still working", Utc::now()).unwrap();
    plan.user_turn = Some(
        store
            .prepare_recorded_user(
                NewMessage {
                    id: Some("msg_interrupted".into()),
                    role: "user".into(),
                    content: "continue".repeat(256),
                    partial: false,
                    finish_reason: None,
                },
                None,
                plan.at,
            )
            .unwrap(),
    );
    let result = store.commit_auto_clear_with_writer(plan, |_, _| {
        interrupted = Some((fs::read(&log)?, fs::read(&metadata)?));
        Err(io::Error::other("audit publication failed"))
    });
    assert!(result.is_err());
    assert_eq!(fs::read(&log).unwrap(), original);
    assert_eq!(store.get_thread(id).unwrap(), before);

    // Restore exactly the files a process exit before audit publication would leave.
    let (orphan_log, orphan_metadata) = interrupted.unwrap();
    for budget in [4096, serde_json::to_vec(&before.messages[0]).unwrap().len()] {
        crate::storage::atomic_private(&log, &orphan_log).unwrap();
        crate::storage::atomic_private(&metadata, &orphan_metadata).unwrap();
        let reopened = ThreadStore::open(&root).unwrap();
        assert_ne!(fs::read(&log).unwrap(), original);
        let page = reopened.get_thread_tail_limited(id, budget, 1, None).unwrap();
        assert_eq!(page.thread.messages, before.messages);
        assert!(!page.has_more);
        assert_eq!(fs::read(&log).unwrap(), original);
    }
    let reopened = ThreadStore::open(&root).unwrap();
    let recovered = reopened.get_thread(id).unwrap();
    assert_eq!(recovered, before);
    assert_eq!(recovered.verified_history().unwrap().0, before.messages);
    assert_eq!(fs::read(&log).unwrap(), original);
    reopened
        .commit_auto_clear(recovered.plan_clear("retry", Utc::now()).unwrap())
        .unwrap();
    let retried = reopened.get_thread(id).unwrap();
    assert!(retried.verified_history().unwrap().1);
}

#[test]
fn append_recovers_orphan_after_a_previous_verified_clear() {
    let root = crate::storage::tests::temp_root("snapshot-retry");
    let (store, before) = prepared_thread(&root);
    let id = &before.id;
    store
        .commit_auto_clear(before.plan_clear("original", Utc::now()).unwrap())
        .unwrap();
    let append = |content: &str| {
        store
            .append_message(
                id,
                NewMessage {
                    id: None,
                    role: "assistant".into(),
                    content: content.into(),
                    finish_reason: None,
                    partial: false,
                },
                Utc::now(),
            )
            .unwrap()
            .1
    };
    let prior = append("more work");
    let plan = prior.plan_clear("more work", Utc::now()).unwrap();
    // Simulate a crash after syncing the second snapshot, before publishing its audit.
    {
        let _lock = store.thread_lock().unwrap();
        store
            .append_message_locked(
                id,
                snapshot_id(&prior, prior.messages.len(), &plan.summary),
                "assistant".into(),
                plan.summary,
                None,
                false,
                Some(KIND.into()),
                None,
                plan.at,
            )
            .unwrap();
    }
    let after = append("continued");
    assert_eq!(after.clear_events, prior.clear_events);
    let (history, active) = after.verified_history().unwrap();
    assert!(active);
    assert_eq!(history.len(), 3);
    assert_eq!(history[1].content, "more work");
    assert_eq!(history[2].content, "continued");
    assert_eq!(store.get_thread(id).unwrap(), after);
}

#[test]
fn audit_rename_that_landed_despite_error_keeps_verified_boundary() {
    let root = crate::storage::tests::temp_root("snapshot-published");
    let (store, before) = prepared_thread(&root);
    let plan = before.plan_clear("still working", Utc::now()).unwrap();
    let result = store.commit_auto_clear_with_writer(plan, |path, bytes| {
        atomic(path, bytes, None)?;
        Err(io::Error::other("failed after rename"))
    });
    let bundle = result.unwrap();
    let profile = store
        .thread_profile(&ThreadKey::parse(&before.id).unwrap())
        .unwrap();
    assert_eq!(profile.runtime.generation, 1);
    assert_eq!(
        profile.runtime.last_bookmark_sha,
        Some(bundle.content_sha256)
    );
    let saved = store.get_thread(&before.id).unwrap();
    let (history, active) = saved.verified_history().unwrap();
    assert!(active);
    assert_eq!(history.len(), 1);
    assert!(history[0].is_handoff_snapshot());
}

#[test]
fn thread_prompt_guard_failed_user_append_preserves_clear_and_compact_state() {
    let root = crate::storage::tests::TempDir::new("user-append-full");
    let (mut store, before) = prepared_thread(root.path());
    let id = &before.id;
    let key = ThreadKey::parse(id).unwrap();
    let profile = store.thread_profile(&key).unwrap();
    let global = store.context_policy().unwrap();
    let now = Utc::now();
    let user = store
        .prepare_recorded_user(
            NewMessage {
                id: Some("msg_full".into()),
                role: "user".into(),
                content: "a".repeat(8000),
                partial: false,
                finish_reason: None,
            },
            None,
            now,
        )
        .unwrap();
    let mut plan = before.plan_clear("work in progress", now).unwrap();
    // The snapshot alone fits. Only the following user message exceeds the limit.
    store.max_thread_log_bytes =
        fs::metadata(store.messages_path(id)).unwrap().len() + plan.summary.len() as u64 + 1024;
    plan.expected = Some((profile.revision, Box::new(global.clone())));
    plan.user_turn = Some(user.clone());
    assert!(store.commit_auto_clear(plan).is_err());
    assert!(
        store
            .commit_projection(
                id,
                profile.revision,
                &global,
                before.messages.last().map(|m| m.id.as_str()),
                Some(super::profile::Projection {
                    entries: 1, handoff_id: None, summarized: false,
                }),
                None, false, false, Some(user),
                now
            )
            .is_err()
    );
    let reopened = ThreadStore::open(root.path()).unwrap();
    assert_eq!(reopened.get_thread(id).unwrap(), before);
    let after = reopened.thread_profile(&key).unwrap();
    assert_eq!(after.revision, profile.revision);
    assert_eq!(after.runtime, profile.runtime);
    assert!(reopened.load_bookmark(&key).unwrap().is_none());
}
