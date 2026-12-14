//! Automatic clears move the model boundary without deleting the user's transcript.
use super::{handoff::sanitize_handoff, *};
use fw_hooks::handoff_snapshot::{self as snapshot, HandoffSnapshotOptions};
use serde_json::json;

const KIND: &str = "handoff_snapshot";

pub(crate) struct PendingClear {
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
    pub(crate) fn verified_history(&self) -> Result<(&[ThreadMessage], bool), StoreError> {
        let (history, active) = self.post_clear_messages();
        let corrupt = || StoreError::Corrupt("missing or invalid context handoff".into());
        let latest = self
            .messages
            .iter()
            .rposition(|m| m.kind.as_deref() == Some(KIND));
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
        Ok((history, active))
    }

    pub(crate) fn plan_clear(
        &self,
        assistant: &str,
        at: DateTime<Utc>,
    ) -> Result<PendingClear, StoreError> {
        // Redact the entire source before the hook truncates or quotes any excerpt.
        let safe = redact_portable(assistant, MAX_MESSAGE_CONTENT_BYTES)?;
        let safe = crate::harness_api::redact_text(&safe);
        if !safe
            .lines()
            .any(|line| !line.trim().is_empty() && line.trim() != fw_core::secrets::REDACTED)
        {
            return Err(StoreError::InvalidInput("no safe handoff content".into()));
        }
        let event = json!({"provider": self.provider, "session_id": self.id, "last_assistant_message": safe});
        let data = snapshot::build_snapshot(
            event.as_object().unwrap(),
            &HandoffSnapshotOptions {
                workspace_state: false,
                ..Default::default()
            },
            Default::default(),
            &[],
            Some(&self.id),
            at.timestamp(),
        );
        let rendered = std::str::from_utf8(&data).map_err(io::Error::other)?;
        let summary = sanitize_handoff(&crate::harness_api::redact_text(rendered))?;
        Ok(PendingClear {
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
    /// The clear audit is the commit point. Never publish it or dispatch the reduced
    /// prompt until the synced JSONL snapshot has been read back under the thread lock.
    pub(crate) fn commit_auto_clear(&self, plan: PendingClear) -> Result<(), StoreError> {
        let id = &plan.thread_id;
        let _lock = self.thread_lock()?;
        let path = self.thread_path(id)?;
        let thread = self.load_thread(id, &path)?;
        thread.verified_history()?;
        if thread.created_at != plan.created_at
            || thread.archived
            || thread.messages.last().is_none_or(|m| m.id != plan.tail)
            || !self.context_policy()?.auto_clear_enabled
        {
            return Err(StoreError::HistoryChanged);
        }
        let count = thread.messages.len();
        let msg_id = snapshot_id(&thread, count, &plan.summary);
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
        let (saved, _) = self.append_message_locked(
            id,
            msg_id,
            "assistant".into(),
            plan.summary,
            None,
            false,
            Some(KIND.into()),
            None,
            plan.at,
        )?;
        let mut verified = self.load_thread(id, &path)?;
        if verified.messages.last() != Some(&saved) {
            return Err(StoreError::Corrupt("snapshot readback failed".into()));
        }
        verified.clear_events = audit;
        verified.verified_history()?;
        let audit_path = self.clear_events_path(id)?;
        atomic(&audit_path, &bytes, None)?;
        if read(&audit_path, MAX_CLEAR_EVENTS_FILE_BYTES)? != bytes {
            return Err(StoreError::Corrupt(
                "clear audit verification failed".into(),
            ));
        }
        Ok(())
    }
}

#[test]
fn context_policy_snapshot_write_failure_keeps_original_history() {
    let root = crate::storage::tests::temp_root("snapshot-full");
    let mut store = ThreadStore::open(&root).unwrap();
    let now = Utc::now();
    let id = MAIN_CONSOLE_THREAD_ID;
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
    store.max_thread_log_bytes = fs::metadata(store.messages_path(id)).unwrap().len();
    let plan = before.plan_clear("still working", now).unwrap();
    assert!(store.commit_auto_clear(plan).is_err());
    assert_eq!(store.get_thread(id).unwrap(), before);
}
