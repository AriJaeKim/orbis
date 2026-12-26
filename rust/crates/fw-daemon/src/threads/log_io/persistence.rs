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
        let ceiling =
            Self::parse_permission_ceiling_safe(self.permission_ceiling_bytes(id)?.as_deref());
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
}
