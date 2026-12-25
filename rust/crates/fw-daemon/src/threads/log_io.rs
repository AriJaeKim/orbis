#![forbid(unsafe_code)]

use super::{
    model::{
        MAX_MESSAGE_CONTENT_BYTES, MAX_THREAD_FILE_BYTES, NewMessage, NewThread,
        STORE_SCHEMA_VERSION, StoreError, StoredPermissionCeiling, StoredThread, StoredThreadBody,
        ThreadCeiling, ThreadMessage, ThreadRecord,
    },
    store::ThreadStore,
    validation::{
        generate_id, parse_strict_record, validate_finish_reason, validate_id,
        validate_message_metadata, validate_output_kind, validate_project_id, validate_role,
        validate_thread_role, validate_timestamp,
    },
    verified_log::Prefix,
};
use crate::storage::{atomic, read};
use chrono::{DateTime, Utc};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

impl ThreadStore {
    pub(super) fn write_thread_metadata(&self, thread: &ThreadRecord) -> Result<(), StoreError> {
        #[cfg(test)]
        if self.fail_metadata_write {
            return Err(io::Error::other("injected metadata write failure").into());
        }
        let path = self.thread_path(&thread.id)?;
        atomic(&path, &Self::thread_metadata_bytes(thread)?, None)?;
        Ok(())
    }

    pub(super) fn delegate_path(&self, id: &str) -> Result<PathBuf, StoreError> {
        validate_id(id)?;
        Ok(self.delegates_dir.join(format!("{id}.json")))
    }

    pub(crate) fn delegate_live_path(&self, id: &str) -> Result<PathBuf, StoreError> {
        Ok(self.delegate_path(id)?.with_extension("live.lock"))
    }

    pub(crate) fn delegate_handover_path(&self, id: &str) -> Result<PathBuf, StoreError> {
        Ok(self.delegate_path(id)?.with_extension("handover.lock"))
    }

    /// Structured-output state beside the record. Folder scans skip it: it is not `.json`.
    pub(super) fn delegate_structured_path(&self, id: &str) -> Result<PathBuf, StoreError> {
        Ok(self.delegate_path(id)?.with_extension("structured"))
    }

    pub(super) fn messages_path(&self, id: &str) -> PathBuf {
        self.threads_dir.join(format!("{id}.messages.jsonl"))
    }

    pub(super) fn clear_events_path(&self, id: &str) -> Result<PathBuf, StoreError> {
        validate_id(id)?;
        Ok(self.clear_events_dir.join(format!("{id}.json")))
    }

    // A clear's audit stays staged here until its log swap commits.
    pub(super) fn pending_clear_events_path(&self, id: &str) -> Result<PathBuf, StoreError> {
        validate_id(id)?;
        Ok(self.clear_events_dir.join(format!("{id}.json.pending")))
    }

    // The pre-clear log is retained here until the clear's outcome is reconciled.
    pub(super) fn pre_clear_log_path(&self, id: &str) -> PathBuf {
        self.threads_dir
            .join(format!("{id}.messages.jsonl.pre-clear"))
    }

    pub(super) fn permission_ceiling_path(&self, id: &str) -> Result<PathBuf, StoreError> {
        validate_id(id)?;
        Ok(self.permission_ceilings_dir.join(format!("{id}.json")))
    }

    pub(super) fn permission_ceiling_bytes(&self, id: &str) -> Result<Option<Vec<u8>>, StoreError> {
        let path = self.permission_ceiling_path(id)?;
        match read(&path, 64 * 1024) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(_) => Ok(None),
        }
    }

    pub(super) fn permission_ceiling_snapshot_bytes(
        &self,
        id: &str,
    ) -> Result<Option<Vec<u8>>, StoreError> {
        let path = self.permission_ceiling_path(id)?;
        match read(&path, 64 * 1024) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) fn parse_permission_ceiling_safe(raw: Option<&[u8]>) -> ThreadCeiling {
        use crate::runner::PermissionMode;
        raw.and_then(|bytes| parse_strict_record::<StoredPermissionCeiling>(bytes, 64 * 1024).ok())
            .filter(|stored| stored.schema_version == STORE_SCHEMA_VERSION)
            .and_then(|stored| {
                let mode = PermissionMode::parse(&stored.permission_ceiling).ok()?;
                let selected = stored.user_selected || mode != PermissionMode::Supervised;
                Some(ThreadCeiling::new(mode, selected))
            })
            .unwrap_or_else(|| ThreadCeiling::new(PermissionMode::ReadOnly, false))
    }

    // Serialize metadata in the base on-disk format so rolled-back readers still parse it.
    pub(super) fn thread_metadata_bytes(thread: &ThreadRecord) -> Result<Vec<u8>, StoreError> {
        let envelope = StoredThread {
            schema_version: STORE_SCHEMA_VERSION,
            thread: StoredThreadBody {
                pending_title: thread.pending_title,
                id: thread.id.clone(),
                title: thread.title.clone(),
                provider: thread.provider.clone(),
                model: thread.model.clone(),
                created_at: thread.created_at.clone(),
                updated_at: thread.updated_at.clone(),
                messages: Vec::new(),
                project_id: thread.project_id.clone(),
                role: thread.role.clone(),
            },
            message_count: Some(thread.messages.len()),
        };
        Ok(serde_json::to_vec(&envelope).map_err(io::Error::other)?)
    }

    pub(super) fn initialize_log(&self, thread: &ThreadRecord) -> Result<(), StoreError> {
        let mut bytes = Vec::new();
        for message in &thread.messages {
            serde_json::to_writer(&mut bytes, message).map_err(io::Error::other)?;
            bytes.push(b'\n');
        }
        self.check_log_append_size(bytes.len() as u64)?;
        let path = self.messages_path(&thread.id);
        crate::storage::regular_exists_no_follow(&path)?;
        atomic(&path, &bytes, None)?;
        self.write_thread_metadata(thread)
    }

    pub(super) fn read_thread_file(
        &self,
        id: &str,
        path: &Path,
    ) -> Result<StoredThread, StoreError> {
        Self::parse_thread_file(id, &Self::thread_bytes(id, path)?)
    }

    pub(super) fn thread_bytes(expected_id: &str, path: &Path) -> Result<Vec<u8>, StoreError> {
        read(path, MAX_THREAD_FILE_BYTES).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => StoreError::NotFound(format!("thread {expected_id}")),
            io::ErrorKind::InvalidData => StoreError::Corrupt(e.to_string()),
            _ => StoreError::Io(e),
        })
    }

    pub(super) fn parse_thread_file(
        expected_id: &str,
        bytes: &[u8],
    ) -> Result<StoredThread, StoreError> {
        let stored: StoredThread = parse_strict_record(bytes, MAX_THREAD_FILE_BYTES)?;
        if stored.schema_version != STORE_SCHEMA_VERSION {
            return Err(StoreError::Corrupt(format!(
                "unsupported thread schema_version {}",
                stored.schema_version
            )));
        }
        let body = &stored.thread;
        validate_id(&body.id).map_err(|e| StoreError::Corrupt(e.to_string()))?;
        if body.id != expected_id {
            return Err(StoreError::Corrupt(
                "thread id does not match filename".into(),
            ));
        }
        validate_timestamp(&body.created_at)?;
        validate_timestamp(&body.updated_at)?;
        if let Some(project_id) = body.project_id.as_deref() {
            validate_project_id(project_id).map_err(|e| StoreError::Corrupt(e.to_string()))?;
        }
        if let Some(role) = body.role.as_deref() {
            validate_thread_role(role).map_err(|e| StoreError::Corrupt(e.to_string()))?;
        }
        if stored.message_count.is_some() && !body.messages.is_empty() {
            return Err(StoreError::Corrupt(
                "metadata contains inline messages".into(),
            ));
        }
        for message in &body.messages {
            Self::validate_stored_message(message)?;
        }
        Ok(stored)
    }

    pub(super) fn validate_stored_message(message: &ThreadMessage) -> Result<(), StoreError> {
        validate_id(&message.id).map_err(|e| StoreError::Corrupt(e.to_string()))?;
        validate_role(&message.role).map_err(|e| StoreError::Corrupt(e.to_string()))?;
        if let Some(reason) = message.finish_reason.as_deref() {
            validate_finish_reason(reason).map_err(|e| StoreError::Corrupt(e.to_string()))?;
        }
        if let Some(kind) = message.kind.as_deref() {
            validate_output_kind(kind).map_err(|e| StoreError::Corrupt(e.to_string()))?;
        }
        if let Some(metadata) = message.metadata.as_ref() {
            validate_message_metadata(metadata).map_err(|e| StoreError::Corrupt(e.to_string()))?;
        }
        validate_timestamp(&message.created_at)
    }

    pub(super) fn check_log_append_size(&self, bytes: u64) -> Result<(), StoreError> {
        if bytes > self.max_thread_log_bytes {
            return Err(StoreError::InvalidInput(
                "message log exceeds storage limit".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn open_message_log(
        &self,
        path: &Path,
        options: &mut OpenOptions,
    ) -> Result<(File, fs::Metadata), StoreError> {
        crate::storage::regular(path, options).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => StoreError::Corrupt("message log missing".into()),
            _ => StoreError::Io(e),
        })
    }

    /// Return the end of complete records and the start of the last such record.
    fn read_message_log(
        &self,
        file: &File,
        thread: &mut ThreadRecord,
        message_count: usize,
    ) -> Result<Prefix, StoreError> {
        if let Some(prefix) = self.cached_prefix(file, thread, message_count)? {
            return Ok(prefix);
        }
        let mut hash = blake3::Hasher::new();
        if file.metadata()?.len() > self.max_thread_log_bytes {
            return Err(StoreError::Corrupt(
                "message log exceeds storage limit".into(),
            ));
        }
        let mut reader = BufReader::new(file.take(self.max_thread_log_bytes.saturating_add(1)));
        let mut line = Vec::new();
        let mut ids = HashSet::new();
        let mut complete_bytes = 0;
        let mut last_start = 0;
        let mut last_line_start = 0;
        loop {
            line.clear();
            // A legacy message can occupy almost the entire old record.
            (&mut reader)
                .take(MAX_THREAD_FILE_BYTES as u64 + 1)
                .read_until(b'\n', &mut line)?;
            if complete_bytes + line.len() as u64 > self.max_thread_log_bytes {
                return Err(StoreError::Corrupt(
                    "message log exceeds storage limit".into(),
                ));
            }
            if line.len() > MAX_THREAD_FILE_BYTES {
                return Err(StoreError::Corrupt(
                    "message log line exceeds storage limit".into(),
                ));
            }
            if crate::dynamic_rag::cancel::cancelled() {
                return Err(io::Error::from(io::ErrorKind::Interrupted).into());
            }
            if line.last() != Some(&b'\n') {
                break;
            }
            #[cfg(test)]
            {
                self.logs.lock().unwrap().parsed += 1;
            }
            let message = parse_strict_record::<ThreadMessage>(&line, MAX_THREAD_FILE_BYTES)
                .and_then(|message| {
                    Self::validate_stored_message(&message)?;
                    if !ids.insert(message.id.clone()) {
                        return Err(StoreError::Corrupt("duplicate message id in log".into()));
                    }
                    Ok(message)
                });
            let message = match message {
                Ok(message) => message,
                Err(error) => {
                    if thread.messages.len() < message_count || !reader.fill_buf()?.is_empty() {
                        return Err(error);
                    }
                    eprintln!(
                        "warning: ignoring invalid final message in thread {}: {error}",
                        thread.id
                    );
                    break;
                }
            };
            hash.update(&line);
            // Projection rollback removes only the user, even if it immediately
            // follows a previously committed snapshot.
            last_line_start = complete_bytes;
            // A recorded automatic clear writes a snapshot and its user turn
            // together. Recovery must truncate both if the audit never landed.
            if !thread
                .messages
                .last()
                .is_some_and(ThreadMessage::is_handoff_snapshot)
                || message.role != "user"
            {
                last_start = complete_bytes;
            }
            complete_bytes += line.len() as u64;
            thread.messages.push(message);
        }
        if thread.messages.len() < message_count {
            return Err(StoreError::Corrupt(
                "message log is missing committed entries".into(),
            ));
        }
        if thread.messages.len() > message_count {
            // The last complete append survived a crash before metadata replacement.
            thread
                .updated_at
                .clone_from(&thread.messages.last().unwrap().created_at);
        }
        Ok(Prefix {
            end: complete_bytes,
            last_start,
            last_line_start,
            hash,
            ids,
        })
    }

    fn read_reconciled_log(
        &self,
        file: &File,
        thread: &mut ThreadRecord,
        count: usize,
    ) -> Result<Prefix, StoreError> {
        let prefix = self.read_message_log(file, thread, count)?;
        thread.clear_events = self.reconcile_clear(thread, Some(count))?;
        if thread.messages.len() == count {
            // Under the writer lock the validated prefix contains no pending row,
            // even if the writer left an unterminated fragment after it.
            let pending = self.projection_pending_path(&thread.id);
            if crate::storage::regular_exists_no_follow(&pending)? {
                crate::storage::remove_if_present(&pending)?;
            }
        }
        if (thread.messages.len() > count
            && self.rollback_orphan_projection(thread, prefix.last_line_start)?)
            || self.rollback_orphan_snapshot(thread, prefix.last_start)?
        {
            // The surviving prefix has a different digest and ID set.
            let mut file = file;
            file.rewind()?;
            let committed = thread.messages.len();
            thread.messages.clear();
            return self.read_message_log(file, thread, committed);
        }
        Ok(prefix)
    }

    pub(super) fn load_log(
        &self,
        thread: &mut ThreadRecord,
        count: usize,
        hot: bool,
    ) -> Result<blake3::Hash, StoreError> {
        let (log, _) = self.open_message_log(
            &self.messages_path(&thread.id),
            OpenOptions::new().read(true),
        )?;
        let prefix = self.read_reconciled_log(&log, thread, count)?;
        let digest = prefix.hash.finalize();
        if prefix.end == log.metadata()?.len() && thread.messages.len() == count {
            self.remember(thread, prefix, hot);
        }
        Ok(digest)
    }

    /// Bind a search result to the exact verified log, current title, scope
    /// and clear audit under the normal thread lock, including legacy records.
    pub(crate) fn search_record(
        &self,
        id: &str,
        key: &mut blake3::Hasher,
    ) -> Result<ThreadRecord, StoreError> {
        let path = self.thread_path(id)?;
        let _guard = self.thread_lock()?;
        let (mut row, count) = self.read_thread_record(id, &path)?;
        if let Some(count) = count {
            let digest = self.load_log(&mut row, count, true)?;
            key.update(digest.as_bytes());
        } else {
            row.clear_events = self.reconcile_clear(&row, None)?;
            serde_json::to_writer(&mut *key, &row.messages).map_err(io::Error::other)?;
        }
        super::project_assignment::NativeLeads::default().apply(self, &mut row)?;
        let fields = (
            &row.id,
            &row.created_at,
            &row.title,
            &row.project_id,
            &row.clear_events,
        );
        serde_json::to_writer(key, &fields).map_err(io::Error::other)?;
        Ok(row)
    }

    // Read metadata only; callers load the log and reconcile clear events under the lock.
    pub(super) fn read_thread_record(
        &self,
        id: &str,
        path: &Path,
    ) -> Result<(ThreadRecord, Option<usize>), StoreError> {
        let ceiling = Self::parse_permission_ceiling_safe(
            self.permission_ceiling_bytes(id)?.as_deref(),
        );
        Ok(Self::thread_record(
            self.read_thread_file(id, path)?,
            self.read_preferences(id)?,
            ceiling,
        ))
    }

    pub(super) fn thread_record(
        stored: StoredThread,
        preferences: super::model::ThreadPreferences,
        permission_ceiling: ThreadCeiling,
    ) -> (ThreadRecord, Option<usize>) {
        let StoredThread {
            thread: body,
            message_count,
            ..
        } = stored;
        let thread = ThreadRecord {
            id: body.id,
            pending_title: body.pending_title && preferences.title.is_none(),
            title: preferences.title.unwrap_or(body.title),
            provider: preferences.provider.unwrap_or(body.provider),
            model: preferences.model.unwrap_or(body.model),
            created_at: body.created_at,
            updated_at: body.updated_at,
            messages: body.messages,
            clear_events: Vec::new(),
            project_id: body.project_id,
            role: body.role,
            permission_ceiling: Some(permission_ceiling),
            effort: preferences.effort,
            pinned: preferences.pinned,
            settled: preferences.settled_override,
            starred: preferences.starred,
            archived: preferences.archived,
        };
        (thread, message_count)
    }

    pub(super) fn load_thread_state(
        &self,
        id: &str,
        path: &Path,
    ) -> Result<(ThreadRecord, Option<usize>), StoreError> {
        let (mut thread, message_count) = self.read_thread_record(id, path)?;
        if let Some(count) = message_count {
            self.load_log(&mut thread, count, true)?;
        } else {
            thread.clear_events = self.reconcile_clear(&thread, None)?;
        }
        Ok((thread, message_count))
    }

    pub(super) fn load_thread(&self, id: &str, path: &Path) -> Result<ThreadRecord, StoreError> {
        let (mut thread, _) = self.load_thread_state(id, path)?;
        super::project_assignment::NativeLeads::default().apply(self, &mut thread)?;
        Ok(thread)
    }

    /// Append a message to an existing thread. Syncing the log commits the message.
    /// If metadata replacement fails afterward, readers recover the message from the log.
    pub fn append_message(
        &self,
        thread_id: &str,
        input: NewMessage,
        now: DateTime<Utc>,
    ) -> Result<(ThreadMessage, ThreadRecord), StoreError> {
        self.append_message_with_metadata(thread_id, input, None, now)
    }

    /// Only typed assistant output, never a role inferred from transcript text.
    pub(crate) fn append_tool_output(
        &self,
        id: &str,
        project: &str,
        content: &str,
        mut metadata: serde_json::Value,
        now: DateTime<Utc>,
    ) -> Result<(ThreadMessage, ThreadRecord), StoreError> {
        validate_project_id(project)?;
        metadata["project_id"] = serde_json::json!(project);
        validate_message_metadata(&metadata)?;
        if content.is_empty() || content.len() > MAX_MESSAGE_CONTENT_BYTES {
            return Err(StoreError::InvalidInput("invalid tool output size".into()));
        }
        let _guard = self.thread_lock()?;
        let thread = self.load_thread(id, &self.thread_path(id)?)?;
        if thread.archived || thread.project_id.as_deref() != Some(project) {
            return Err(StoreError::InvalidInput("invalid tool output scope".into()));
        }
        self.append_message_locked(
            id,
            generate_id("msg")?,
            "assistant".into(),
            content.into(),
            None,
            false,
            Some("tool_output".into()),
            Some(metadata),
            now,
        )
    }

    pub(crate) fn prepare_recorded_user(
        &self,
        input: NewMessage,
        metadata: Option<serde_json::Value>,
        now: DateTime<Utc>,
    ) -> Result<ThreadMessage, StoreError> {
        if input.role != "user"
            || input.content.is_empty()
            || input.content.len() > MAX_MESSAGE_CONTENT_BYTES
        {
            return Err(StoreError::InvalidInput("invalid recorded prompt".into()));
        }
        let user = ThreadMessage {
            id: input
                .id
                .ok_or_else(|| StoreError::InvalidInput("missing prompt id".into()))?,
            role: input.role,
            content: input.content,
            created_at: now.to_rfc3339(),
            finish_reason: input.finish_reason,
            partial: input.partial,
            kind: None,
            metadata,
        };
        Self::validate_stored_message(&user)?;
        Ok(user)
    }

    pub(crate) fn append_message_with_metadata(
        &self,
        thread_id: &str,
        input: NewMessage,
        metadata: Option<serde_json::Value>,
        now: DateTime<Utc>,
    ) -> Result<(ThreadMessage, ThreadRecord), StoreError> {
        if let Some(meta) = &metadata {
            validate_message_metadata(meta)?;
        }
        validate_role(&input.role)?;
        if let Some(reason) = input.finish_reason.as_deref() {
            validate_finish_reason(reason)?;
        }
        if input.content.is_empty() || input.content.len() > MAX_MESSAGE_CONTENT_BYTES {
            return Err(StoreError::InvalidInput(
                "message content must be 1..=131072 bytes".into(),
            ));
        }
        let msg_id = match input.id {
            Some(id) => {
                validate_id(&id)?;
                id
            }
            None => generate_id("msg")?,
        };
        let _guard = self.thread_lock()?;
        self.append_message_locked(
            thread_id,
            msg_id,
            input.role,
            input.content,
            input.finish_reason,
            input.partial,
            None,
            metadata,
            now,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn append_message_locked(
        &self,
        thread_id: &str,
        msg_id: String,
        role: String,
        content: String,
        finish_reason: Option<String>,
        partial: bool,
        kind: Option<String>,
        metadata: Option<serde_json::Value>,
        now: DateTime<Utc>,
    ) -> Result<(ThreadMessage, ThreadRecord), StoreError> {
        let message = ThreadMessage {
            id: msg_id,
            role,
            content,
            created_at: now.to_rfc3339(),
            partial: partial || matches!(finish_reason.as_deref(), Some("length" | "max_tokens")),
            finish_reason,
            kind,
            metadata,
        };
        self.append_batch_locked(thread_id, message, None)
    }

    pub(super) fn append_batch_locked(
        &self,
        thread_id: &str,
        message: ThreadMessage,
        following: Option<ThreadMessage>,
    ) -> Result<(ThreadMessage, ThreadRecord), StoreError> {
        self.append_with_profile_locked(
            thread_id,
            message,
            following,
            None::<fn() -> Result<(), StoreError>>,
        )
    }

    pub(crate) fn create_chat(
        &self,
        input: NewThread,
        initial: Option<(&str, bool)>,
        pending_title: bool,
        effort: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<ThreadRecord, StoreError> {
        let Some((content, partial)) = initial else {
            let _guard = self.thread_lock()?;
            return self.create_chat_locked(input, None, Vec::new(), pending_title, effort, now);
        };
        if content.is_empty() || content.len() > MAX_MESSAGE_CONTENT_BYTES {
            return Err(StoreError::InvalidInput(
                "message content must be 1..=131072 bytes".into(),
            ));
        }
        let message = ThreadMessage {
            id: generate_id("msg")?,
            role: "user".to_owned(),
            content: content.to_owned(),
            created_at: now.to_rfc3339(),
            finish_reason: None,
            partial,
            kind: None,
            metadata: None,
        };
        let _guard = self.thread_lock()?;
        self.create_chat_locked(input, None, vec![message], pending_title, effort, now)
    }

    pub(super) fn resolve_placeholder(title: &mut String, message: &ThreadMessage) {
        if message.role != "user" || !crate::text_generation_prompts::is_placeholder_thread_title(title) {
            return;
        }
        let safe = crate::harness_api::redact_text(&message.content);
        let line = safe.trim().lines().next().unwrap_or_default();
        let bounded = crate::dynamic_rag::truncate_utf8_bytes(line, super::MAX_TITLE_LEN);
        if let Ok(candidate) = super::validate_title(bounded) {
            *title = candidate;
        }
    }

    pub(super) fn append_with_profile_locked(
        &self,
        thread_id: &str,
        message: ThreadMessage,
        following: Option<ThreadMessage>,
        publish: Option<impl FnOnce() -> Result<(), StoreError>>,
    ) -> Result<(ThreadMessage, ThreadRecord), StoreError> {
        let msg_id = message.id.clone();
        let path = self.thread_path(thread_id)?;
        let (mut thread, message_count) = self.read_thread_record(thread_id, &path)?;
        let count = match message_count {
            Some(count) => count,
            None => {
                let mut ids = HashSet::new();
                for message in &thread.messages {
                    if message.id == msg_id {
                        return Err(StoreError::AlreadyExists(format!("message {msg_id}")));
                    }
                    if !ids.insert(&message.id) {
                        return Err(StoreError::Corrupt("duplicate legacy message id".into()));
                    }
                }
                self.initialize_log(&thread)?;
                let count = thread.messages.len();
                thread.messages.clear();
                count
            }
        };
        let (mut log, meta) = self.open_message_log(
            &self.messages_path(thread_id),
            OpenOptions::new().read(true).write(true),
        )?;
        let mut prefix = self.read_reconciled_log(&log, &mut thread, count)?;
        let complete_bytes = prefix.end;
        if !prefix.ids.insert(msg_id.clone()) {
            return Err(StoreError::AlreadyExists(format!("message {msg_id}")));
        }
        let stamp = message.created_at.clone();
        let mut line = serde_json::to_vec(&message).map_err(io::Error::other)?;
        line.push(b'\n');
        if let Some(next) = &following {
            if !prefix.ids.insert(next.id.clone()) {
                return Err(StoreError::AlreadyExists(format!("message {}", next.id)));
            }
            serde_json::to_writer(&mut line, next).map_err(io::Error::other)?;
            line.push(b'\n');
        }
        self.check_log_append_size(complete_bytes + line.len() as u64)?;
        if meta.len() != complete_bytes {
            log.set_len(complete_bytes)?;
        }
        log.seek(SeekFrom::Start(complete_bytes))?;
        let pending = self.projection_pending_path(thread_id);
        if publish.is_some() {
            crate::storage::atomic_private(&pending, msg_id.as_bytes())?;
        }
        let paired = publish.is_some();
        let written = (|| -> Result<(), StoreError> {
            log.write_all(&line)?;
            log.sync_all()?;
            // Check the exact synced snapshot before raising the metadata count,
            // while even a failed read can still use the ordinary append rollback.
            if message.is_handoff_snapshot() {
                let mut saved = vec![0; line.len()];
                log.seek(SeekFrom::Start(complete_bytes))?;
                log.read_exact(&mut saved)?;
                if saved != line {
                    return Err(io::Error::other("snapshot readback failed").into());
                }
            }
            Ok(())
        })();
        // Rename commits both writes even if the subsequent directory sync fails.
        // If the receipt cannot be read, leave the marker and log for recovery.
        let written = match (written, publish) {
            (Ok(()), Some(publish)) => match publish() {
                Err(err) if self.projection_committed(thread_id, &msg_id)? => {
                    eprintln!("warning: projection committed despite publication error: {err}");
                    Ok(())
                }
                result => result,
            },
            (result, _) => result,
        };
        if let Err(error) = written {
            if let Err(rollback_error) = log.set_len(complete_bytes).and_then(|()| log.sync_all()) {
                eprintln!(
                    "warning: failed to roll back message log for thread {thread_id}: {rollback_error}"
                );
            } else if paired {
                crate::storage::remove_if_present(&pending)?;
            }
            return Err(error);
        }
        if paired && let Err(err) = crate::storage::remove_if_present(&pending) {
            eprintln!("warning: committed projection marker cleanup failed: {err}");
        }
        if thread.pending_title && message.role == "user" {
            thread.pending_title = false;
            Self::resolve_placeholder(&mut thread.title, &message);
        }
        thread.messages.push(message.clone());
        thread.messages.extend(following);
        thread.updated_at = stamp;
        if let Err(error) = self.write_thread_metadata(&thread) {
            eprintln!("warning: failed to update metadata for thread {thread_id}: {error}");
        } else if parse_strict_record::<ThreadMessage>(&line, MAX_THREAD_FILE_BYTES).is_ok_and(
            |decoded| decoded == message && Self::validate_stored_message(&decoded).is_ok(),
        ) {
            prefix.end += line.len() as u64;
            prefix.hash.update(&line);
            self.remember(&thread, prefix, true);
        }
        Ok((message, thread))
    }
}
