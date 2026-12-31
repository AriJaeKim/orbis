#![forbid(unsafe_code)]

use super::{
    ThreadKey,
    bookmark::{BookmarkInput, BookmarkSource, default_bookmark_writer},
    handoff::sanitize_handoff,
    model::{
        MAX_CLEAR_EVENTS, MAX_CLEAR_EVENTS_FILE_BYTES, STORE_SCHEMA_VERSION, StoreError,
        StoredClearEvents, ThreadClearEvent, ThreadMessage, ThreadRecord,
    },
    store::ThreadStore,
    validation::{generate_id, parse_strict_record, validate_id, validate_timestamp},
};
use crate::storage::{atomic, read};
use chrono::{DateTime, Utc};
use std::{
    fs::{self, OpenOptions},
    io,
    path::Path,
};

impl ThreadStore {
    pub(super) fn serialize_clear_events(
        &self,
        thread_id: &str,
        clear_events: &[ThreadClearEvent],
    ) -> Result<Vec<u8>, StoreError> {
        let envelope = StoredClearEvents {
            schema_version: STORE_SCHEMA_VERSION,
            thread_id: thread_id.to_owned(),
            clear_events: clear_events.to_vec(),
        };
        let bytes = serde_json::to_vec(&envelope)
            .map_err(|e| StoreError::Io(io::Error::other(e.to_string())))?;
        if bytes.len() > MAX_CLEAR_EVENTS_FILE_BYTES {
            return Err(StoreError::InvalidInput(
                "clear events audit exceeds maximum storage size".into(),
            ));
        }
        Ok(bytes)
    }

    pub(super) fn read_clear_events(&self, expected_id: &str) -> Result<Vec<ThreadClearEvent>, StoreError> {
        let path = self.clear_events_path(expected_id)?;
        Ok(self
            .read_clear_events_file(expected_id, &path)?
            .unwrap_or_default())
    }

    pub(super) fn read_clear_events_file(
        &self,
        expected_id: &str,
        path: &Path,
    ) -> Result<Option<Vec<ThreadClearEvent>>, StoreError> {
        let bytes = match read(path, MAX_CLEAR_EVENTS_FILE_BYTES) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                return Err(StoreError::Corrupt(e.to_string()));
            }
            Err(e) => return Err(StoreError::Io(e)),
        };
        let stored: StoredClearEvents = parse_strict_record(&bytes, MAX_CLEAR_EVENTS_FILE_BYTES)?;
        if stored.schema_version != STORE_SCHEMA_VERSION {
            return Err(StoreError::Corrupt(format!(
                "unsupported clear_events schema_version {}",
                stored.schema_version
            )));
        }
        if stored.thread_id != expected_id {
            return Err(StoreError::Corrupt(
                "clear_events thread_id does not match filename".into(),
            ));
        }
        if stored.clear_events.len() > MAX_CLEAR_EVENTS {
            return Err(StoreError::Corrupt(
                "clear_events count exceeds retention cap".into(),
            ));
        }
        for event in &stored.clear_events {
            validate_timestamp(&event.cleared_at)?;
            validate_id(&event.handoff_message_id)
                .map_err(|e| StoreError::Corrupt(e.to_string()))?;
        }
        Ok(Some(stored.clear_events))
    }

    /// Settle a staged clear under the thread lock and return the published audit.
    ///
    /// A clear commits when the original log path switches to its handoff, so it
    /// committed exactly when the visible log starts with the staged handoff message.
    /// Only then is the staged audit published; otherwise it is discarded with no
    /// history event. The retained pre-clear log is dropped once the outcome is known.
    pub(super) fn reconcile_clear(
        &self,
        thread: &ThreadRecord,
        message_count: Option<usize>,
    ) -> Result<Vec<ThreadClearEvent>, StoreError> {
        let pending_path = self.pending_clear_events_path(&thread.id)?;
        let Some(pending) = self.read_clear_events_file(&thread.id, &pending_path)? else {
            return self.read_clear_events(&thread.id);
        };
        let committed = match (pending.last(), thread.messages.first()) {
            (Some(event), Some(first)) => event.handoff_message_id == first.id,
            _ => false,
        };
        if committed {
            let bytes = self.serialize_clear_events(&thread.id, &pending)?;
            atomic(&self.clear_events_path(&thread.id)?, &bytes, None)?;
        } else if message_count.is_some_and(|count| count != thread.messages.len()) {
            // Restore the committed-count guard the staged clear lowered.
            if let Err(error) = self.write_thread_metadata(thread) {
                eprintln!(
                    "warning: failed to restore metadata for thread {}: {error}",
                    thread.id
                );
            }
        }
        crate::storage::remove_if_present(&self.pre_clear_log_path(&thread.id))?;
        crate::storage::remove_if_present(&pending_path)?;
        if committed {
            Ok(pending)
        } else {
            self.read_clear_events(&thread.id)
        }
    }

    // Keep the pre-clear log beside the original until the clear is reconciled.
    pub(super) fn retain_pre_clear_log(&self, log: &Path, backup: &Path) -> io::Result<()> {
        crate::storage::remove_if_present(backup)?;
        if fs::hard_link(log, backup).is_ok() {
            return Ok(());
        }
        // Fall back to a durable copy where hard links are unsupported.
        crate::storage::atomic_with(backup, None, |out| {
            let (mut src, _) = crate::storage::regular(log, OpenOptions::new().read(true))?;
            io::copy(&mut src, out).map(|_| ())
        })
    }

    /// Replace the history with a handoff message and record a bounded clear audit.
    /// The caller supplies the tail ID of the history it summarized.
    ///
    /// Files stay in the base on-disk format: the handoff is swapped onto the
    /// original log path, and the audit is staged until that swap commits.
    pub fn clear_with_handoff(
        &self,
        thread_id: &str,
        expected_last_message_id: &str,
        summary: &str,
        now: DateTime<Utc>,
    ) -> Result<ThreadRecord, StoreError> {
        self.clear_with_handoff_with_writer(
            thread_id,
            expected_last_message_id,
            summary,
            now,
            |path, bytes| atomic(path, bytes, None),
        )
    }

    /// Persist order, each step through `write_file`:
    /// 1. stage the audit beside the published one (never part of history);
    /// 2. retain the pre-clear log, then lower the metadata count to 1, which the
    ///    old log still satisfies, so readers keep seeing the old history;
    /// 3. commit by atomically replacing the original log with the handoff;
    /// 4. publish the staged audit.
    ///
    /// An error in step 3 is ambiguous (the rename may have landed), so both logs
    /// and the staged audit are kept and [`Self::reconcile_clear`] settles the
    /// outcome under the thread lock on the next access.
    pub(super) fn clear_with_handoff_with_writer<F>(
        &self,
        thread_id: &str,
        expected_last_message_id: &str,
        summary: &str,
        now: DateTime<Utc>,
        mut write_file: F,
    ) -> Result<ThreadRecord, StoreError>
    where
        F: FnMut(&Path, &[u8]) -> io::Result<()>,
    {
        validate_id(expected_last_message_id)?;
        let thread_path = self.thread_path(thread_id)?;
        let audit_path = self.clear_events_path(thread_id)?;
        let pending_path = self.pending_clear_events_path(thread_id)?;
        let summary = sanitize_handoff(summary)?;
        let _lock = self.lock_and_recover()?;
        let (mut thread, message_count) = self.load_thread_state(thread_id, &thread_path)?;
        if thread.messages.last().map(|message| message.id.as_str())
            != Some(expected_last_message_id)
        {
            return Err(StoreError::HistoryChanged);
        }
        if message_count.is_none() {
            // Move legacy inline history into the log so every intermediate state stays readable.
            self.initialize_log(&thread)?;
        }
        let original = thread.clone();
        let id = generate_id("msg")?;
        let stamp = now.to_rfc3339();
        thread.clear_events.push(ThreadClearEvent {
            cleared_at: stamp.clone(),
            cleared_count: thread.messages.len(),
            handoff_message_id: id.clone(),
        });
        if thread.clear_events.len() > MAX_CLEAR_EVENTS {
            let excess = thread.clear_events.len() - MAX_CLEAR_EVENTS;
            thread.clear_events.drain(..excess);
        }
        thread.messages = vec![ThreadMessage {
            id,
            role: "assistant".into(),
            content: summary,
            created_at: stamp.clone(),
            finish_reason: None,
            partial: false,
            kind: None,
            metadata: None,
        }];
        thread.updated_at = stamp;
        let mut messages_bytes = Vec::new();
        for message in &thread.messages {
            serde_json::to_writer(&mut messages_bytes, message).map_err(io::Error::other)?;
            messages_bytes.push(b'\n');
        }
        self.check_log_append_size(messages_bytes.len() as u64)?;
        let thread_bytes = Self::thread_metadata_bytes(&thread)?;
        let audit_bytes = self.serialize_clear_events(&thread.id, &thread.clear_events)?;
        let messages_path = self.messages_path(&thread.id);
        let backup_path = self.pre_clear_log_path(&thread.id);
        let discard_staged = || {
            let _ = crate::storage::remove_if_present(&backup_path);
            let _ = crate::storage::remove_if_present(&pending_path);
        };

        let key = ThreadKey::parse(thread_id)?;
        let handoff = &thread.messages[0];
        let tx = self.stage_clear_bookmark(&key, original.clear_events.len(),
            BookmarkInput::handoff(BookmarkSource::Manual, &handoff.content, &handoff.id),
            now, default_bookmark_writer)?;
        if let Err(err) = write_file(&pending_path, &audit_bytes) {
            discard_staged();
            return Err(tx.abort(self, &key, now, err.into()));
        }
        if let Err(err) = self.retain_pre_clear_log(&messages_path, &backup_path) {
            discard_staged();
            return Err(tx.abort(self, &key, now, err.into()));
        }
        if let Err(err) = write_file(&thread_path, &thread_bytes) {
            // The log is untouched, so the original metadata is safe to restore.
            if let Err(restore) = self.write_thread_metadata(&original) {
                eprintln!("warning: failed to restore metadata for thread {thread_id}: {restore}");
            }
            discard_staged();
            return Err(tx.abort(self, &key, now, err.into()));
        }
        self.forget_log(thread_id);
        if let Err(err) = write_file(&messages_path, &messages_bytes) {
            // Preserve both logs for reconcile_clear. Compare against the exact
            // replacement before deciding whether to undo its bookmark.
            match read(&messages_path, messages_bytes.len()) {
                Ok(bytes) if bytes == messages_bytes => { tx.finish(self, &key, now, false); }
                Ok(_) => return Err(tx.abort(self, &key, now, err.into())),
                Err(e) if e.kind() == io::ErrorKind::InvalidData =>
                    return Err(tx.abort(self, &key, now, err.into())),
                Err(_) => {} // Unknown outcome: keep the verified restore point.
            }
            return Err(err.into());
        }
        tx.finish(self, &key, now, false);
        if let Err(err) = write_file(&audit_path, &audit_bytes) {
            eprintln!("warning: deferred clear audit publish for thread {thread_id}: {err}");
            return Ok(thread);
        }
        discard_staged();
        Ok(thread)
    }
}
