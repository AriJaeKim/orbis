impl ThreadStore {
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

    #[allow(clippy::too_many_arguments, reason = "each argument is one field of the saved message")]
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
        if message.role != "user"
            || !crate::text_generation_prompts::is_placeholder_thread_title(title)
        {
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
