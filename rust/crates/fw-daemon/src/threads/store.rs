#![forbid(unsafe_code)]

use super::{
    model::{
        CLEAR_EVENTS_DIR, DELEGATES_DIR, MAIN_CONSOLE_MODEL, MAIN_CONSOLE_PROVIDER,
        MAIN_CONSOLE_ROLE, MAIN_CONSOLE_THREAD_ID, MAIN_CONSOLE_THREAD_TITLE,
        MAIN_ORCHESTRATOR_PROVIDER, MAX_MESSAGE_CONTENT_BYTES, MAX_THREAD_LOG_BYTES, NewThread,
        PROJECT_FEED_MODEL, PROJECT_FEED_ROLE, SESSIONS_DIR, STORE_SCHEMA_VERSION, StoreError,
        StoredContextPolicy, StoredPermissionCeiling, THREADS_DIR, ThreadMessage, ThreadPatch,
        ThreadPreferences, ThreadRecord, is_main_console_id,
    },
    validation::{
        canonical_project_thread_id, generate_id, parse_strict_record, validate_id,
        validate_message_metadata, validate_model, validate_output_kind, validate_project_id,
        validate_thread_provider_name, validate_title,
    },
};
use crate::{
    context_policy::ContextPolicy,
    storage::{atomic, ensure_dir_no_reparse, read, verify_dir_no_reparse},
};
use chrono::{DateTime, Utc};
use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
};

/// Atomic, schema-versioned local store for threads and delegate runs.
#[derive(Debug, Clone)]
pub struct ThreadStore {
    pub(crate) registry: crate::model_registry::ModelRegistry,
    pub(super) listing: std::sync::Arc<std::sync::Mutex<super::listing::ListingCache>>,
    pub(super) logs: super::verified_log::LogCache,
    pub(super) threads_dir: PathBuf,
    pub(super) delegate_cache: super::delegates::DelegateCache,
    pub(super) delegates_dir: PathBuf,
    pub(super) permission_ceilings_dir: PathBuf,
    pub(super) max_thread_log_bytes: u64,
    #[cfg(test)]
    pub(super) fail_metadata_write: bool,
    #[cfg(test)]
    pub(super) fail_profile_write: bool,
    pub(super) clear_events_dir: PathBuf,
    /// Legacy location, read only to import files left by older binaries.
    pub(super) restart_runs_dir: PathBuf,
    /// Lineage rows of `prompt-turns.sqlite3`, connected on first use.
    pub(super) lineage: std::sync::Arc<
        std::sync::Mutex<Option<std::sync::Arc<crate::web_host_routes::durable_turn::Lineage>>>,
    >,
    pub(super) context_policy_path: PathBuf,
}

impl ThreadStore {
    pub(crate) fn state_dir(&self) -> &Path {
        self.threads_dir.parent().unwrap().parent().unwrap()
    }

    /// Open (and initialize if needed) the store under `<state_dir>/sessions`.
    /// Fails closed if any directory in the path is a symlink or NTFS reparse point.
    pub fn open(state_dir: &Path) -> Result<Self, StoreError> {
        verify_dir_no_reparse(state_dir)?;
        let sessions = state_dir.join(SESSIONS_DIR);
        let threads_dir = sessions.join(THREADS_DIR);
        let delegates_dir = sessions.join(DELEGATES_DIR);
        let permission_ceilings_dir = sessions.join("permission-ceilings");
        let clear_events_dir = sessions.join(CLEAR_EVENTS_DIR);
        ensure_dir_no_reparse(&threads_dir)?;
        ensure_dir_no_reparse(&delegates_dir)?;
        ensure_dir_no_reparse(&permission_ceilings_dir)?;
        ensure_dir_no_reparse(&clear_events_dir)?;
        let store = Self {
            registry: crate::model_registry::ModelRegistry::new(state_dir),
            listing: Default::default(),
            logs: Default::default(),
            threads_dir,
            delegate_cache: Default::default(),
            delegates_dir,
            permission_ceilings_dir,
            max_thread_log_bytes: MAX_THREAD_LOG_BYTES,
            #[cfg(test)]
            fail_metadata_write: false,
            #[cfg(test)]
            fail_profile_write: false,
            clear_events_dir,
            restart_runs_dir: sessions.join("restart-runs"),
            lineage: Default::default(),
            context_policy_path: sessions.join("context-policy.json"),
        };
        store.ensure_main_console()?;
        crate::t3_handoff::reconcile_profiles(state_dir, &store);
        Ok(store)
    }

    /// Idempotently guarantee the permanent Main Console thread exists.
    pub fn ensure_main_console(&self) -> Result<ThreadRecord, StoreError> {
        let _guard = self.thread_lock()?;
        self.ensure_main_console_locked(Utc::now())
    }

    pub(super) fn ensure_main_console_locked(
        &self,
        now: DateTime<Utc>,
    ) -> Result<ThreadRecord, StoreError> {
        let path = self.thread_path(MAIN_CONSOLE_THREAD_ID)?;
        if crate::storage::regular_exists_no_follow(&path)? {
            return self.load_thread(MAIN_CONSOLE_THREAD_ID, &path);
        }
        verify_dir_no_reparse(&self.clear_events_dir)?;
        let stamp = now.to_rfc3339();
        let record = ThreadRecord {
            id: MAIN_CONSOLE_THREAD_ID.to_owned(),
            pending_title: false,
            title: MAIN_CONSOLE_THREAD_TITLE.to_owned(),
            provider: MAIN_CONSOLE_PROVIDER.to_owned(),
            model: MAIN_CONSOLE_MODEL.to_owned(),
            created_at: stamp.clone(),
            updated_at: stamp,
            messages: Vec::new(),
            clear_events: Vec::new(),
            project_id: None,
            role: Some(MAIN_CONSOLE_ROLE.to_owned()),
            pinned: false,
            settled: false,
            starred: false,
            archived: false,
        };
        self.initialize_log(&record)?;
        self.write_default_permission_ceiling(&record.id)?;
        Ok(record)
    }

    /// Reject removal (delete/archive) of the permanent Main Console thread.
    pub fn ensure_removable(id: &str) -> Result<(), StoreError> {
        if is_main_console_id(id) {
            return Err(StoreError::InvalidInput(
                "the Main Console thread is permanent and cannot be deleted or archived".into(),
            ));
        }
        Ok(())
    }

    const MAX_CONTEXT_POLICY_BYTES: usize = 16_384;

    pub fn context_policy(&self) -> Result<ContextPolicy, StoreError> {
        let bytes = match read(&self.context_policy_path, Self::MAX_CONTEXT_POLICY_BYTES) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Ok(ContextPolicy::default());
            }
            Err(err) if err.kind() == io::ErrorKind::InvalidData => {
                return Err(StoreError::Corrupt(err.to_string()));
            }
            Err(err) => return Err(err.into()),
        };
        let stored: StoredContextPolicy =
            parse_strict_record(&bytes, Self::MAX_CONTEXT_POLICY_BYTES)?;
        if stored.schema_version != STORE_SCHEMA_VERSION {
            return Err(StoreError::Corrupt(format!(
                "unsupported context_policy schema_version {}",
                stored.schema_version
            )));
        }
        stored
            .context_policy
            .validate_persisted()
            .map_err(|err| StoreError::Corrupt(err.into()))?;
        Ok(stored.context_policy)
    }

    pub fn set_context_policy(&self, policy: ContextPolicy) -> Result<ContextPolicy, StoreError> {
        policy
            .validate()
            .map_err(|err| StoreError::InvalidInput(err.into()))?;
        let envelope = StoredContextPolicy {
            schema_version: STORE_SCHEMA_VERSION,
            context_policy: policy,
        };
        let bytes = serde_json::to_vec(&envelope).map_err(io::Error::other)?;
        if bytes.len() > Self::MAX_CONTEXT_POLICY_BYTES {
            return Err(StoreError::InvalidInput(
                "context policy exceeds maximum serialized size".into(),
            ));
        }
        atomic(&self.context_policy_path, &bytes, None)?;
        Ok(envelope.context_policy)
    }

    pub fn threads_dir(&self) -> &Path {
        &self.threads_dir
    }

    pub fn delegates_dir(&self) -> &Path {
        &self.delegates_dir
    }

    pub fn clear_events_dir(&self) -> &Path {
        &self.clear_events_dir
    }

    pub(super) fn thread_path(&self, id: &str) -> Result<PathBuf, StoreError> {
        validate_id(id)?;
        Ok(self.threads_dir.join(format!("{id}.json")))
    }

    pub(super) fn preferences_path(&self, id: &str) -> PathBuf {
        self.threads_dir.join(format!("{id}.preferences"))
    }

    pub(super) fn deleting_thread_path(&self, id: &str) -> PathBuf {
        self.threads_dir.join(format!("{id}.deleting"))
    }

    pub(crate) fn allows_limit_recovery(&self, id: &str, now_ms: i64) -> bool {
        self.read_preferences(id).is_ok_and(|prefs| {
            !prefs.settled_override && prefs.snoozed_until_ms.is_none_or(|until| until <= now_ms)
        })
    }

    pub(super) fn read_preferences(&self, id: &str) -> Result<ThreadPreferences, StoreError> {
        Self::parse_preferences(self.preference_bytes(id)?.as_deref())
    }

    pub(super) fn preference_bytes(&self, id: &str) -> Result<Option<Vec<u8>>, StoreError> {
        match read(&self.preferences_path(id), Self::MAX_PREFERENCES_BYTES) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    const MAX_PREFERENCES_BYTES: usize = 4096;

    pub(super) fn parse_preferences(raw: Option<&[u8]>) -> Result<ThreadPreferences, StoreError> {
        match raw {
            Some(bytes) => parse_strict_record(bytes, Self::MAX_PREFERENCES_BYTES),
            None => Ok(ThreadPreferences::default()),
        }
    }

    pub(super) fn permission_ceiling_path(&self, id: &str) -> Result<PathBuf, StoreError> {
        validate_id(id)?;
        Ok(self.permission_ceilings_dir.join(format!("{id}.json")))
    }

    pub(super) fn delegate_path(&self, id: &str) -> Result<PathBuf, StoreError> {
        validate_id(id)?;
        Ok(self.delegates_dir.join(format!("{id}.json")))
    }

    pub(crate) fn delegate_live_path(&self, id: &str) -> Result<PathBuf, StoreError> {
        Ok(self.delegate_path(id)?.with_extension("live.lock"))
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

    // Coordinate readers and writers across independently opened stores.
    pub(super) fn thread_lock(&self) -> Result<File, StoreError> {
        let (file, _) = crate::storage::regular(
            &self.threads_dir.join(".threads.lock"),
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false),
        )?;
        file.lock()?;
        Ok(file)
    }

    fn thread_prompt_lock_path(&self, id: &str) -> PathBuf {
        if validate_id(id).is_ok() {
            self.threads_dir.join(format!("{id}.prompt.lock"))
        } else {
            let digest = blake3::hash(id.as_bytes()).to_hex();
            self.threads_dir
                .join(format!("ext-{}.prompt.lock", &digest[..32]))
        }
    }

    fn thread_restore_lock_path(&self, id: &str) -> PathBuf {
        if validate_id(id).is_ok() {
            self.threads_dir.join(format!("{id}.restore.lock"))
        } else {
            let digest = blake3::hash(id.as_bytes()).to_hex();
            self.threads_dir
                .join(format!("ext-{}.restore.lock", &digest[..32]))
        }
    }

    /// Acquire a non-blocking per-thread reservation for an in-flight bookmark restore.
    /// Returns `Ok(None)` when another native or recorded web request is already
    /// delivering a restore for `id`.
    pub(crate) fn try_lock_thread_restore(
        &self,
        id: &str,
    ) -> Result<Option<crate::storage::FileLock>, StoreError> {
        let path = self.thread_restore_lock_path(id);
        Ok(crate::storage::lock(&path)?)
    }

    /// Probe whether any process currently holds the restore lock for `id`,
    /// without creating the lock file if absent.
    pub(crate) fn has_active_thread_restore_lock(&self, id: &str) -> Result<bool, StoreError> {
        let path = self.thread_restore_lock_path(id);
        Ok(crate::storage::is_locked(&path)?)
    }

    /// Acquire a non-blocking cross-process lock for executing a prompt on `id`.
    /// Returns `Ok(None)` when another daemon (e.g. DEV or PROD on shared state)
    /// already holds the lock for this thread.
    pub(crate) fn try_lock_thread_prompt(
        &self,
        id: &str,
    ) -> Result<Option<crate::storage::FileLock>, StoreError> {
        let path = self.thread_prompt_lock_path(id);
        Ok(crate::storage::lock(&path)?)
    }

    /// Probe whether another process currently holds the prompt lock for `id`,
    /// without creating the lock file if absent.
    pub(crate) fn has_active_thread_prompt_lock(&self, id: &str) -> Result<bool, StoreError> {
        let path = self.thread_prompt_lock_path(id);
        Ok(crate::storage::is_locked(&path)?)
    }

    /// Acquire one of `limit` shared cross-process console prompt admission slots.
    /// Returns `Ok(None)` when all slots are currently held across shared-state daemons.
    pub(crate) fn try_lock_console_slot(
        &self,
        limit: usize,
    ) -> Result<Option<crate::storage::FileLock>, StoreError> {
        for slot in 0..limit {
            let path = self.threads_dir.join(format!(".prompt-slot-{slot}.lock"));
            if let Some(lock) = crate::storage::lock(&path)? {
                return Ok(Some(lock));
            }
        }
        Ok(None)
    }

    /// Create and atomically persist a new thread.
    pub fn create_thread(
        &self,
        input: NewThread,
        now: DateTime<Utc>,
    ) -> Result<ThreadRecord, StoreError> {
        let _guard = self.thread_lock()?;
        self.create_thread_locked(input, None, Vec::new(), now)
    }

    /// Create a thread whose first user message is part of the same atomic
    /// creation write, so the thread never exists without it.
    pub fn create_thread_with_user_message(
        &self,
        input: NewThread,
        content: &str,
        partial: bool,
        now: DateTime<Utc>,
    ) -> Result<ThreadRecord, StoreError> {
        self.create_chat(input, Some((content, partial)), false, now)
    }

    pub(crate) fn import_handoff(
        &self,
        title: String,
        messages: Vec<ThreadMessage>,
        now: DateTime<Utc>,
    ) -> Result<ThreadRecord, StoreError> {
        let _guard = self.thread_lock()?;
        self.create_thread_locked(
            NewThread {
                id: None,
                title,
                provider: MAIN_CONSOLE_PROVIDER.into(),
                model: MAIN_CONSOLE_MODEL.into(),
                project_id: None,
            },
            None,
            messages,
            now,
        )
    }

    pub(super) fn create_thread_locked(
        &self,
        input: NewThread,
        role: Option<String>,
        messages: Vec<ThreadMessage>,
        now: DateTime<Utc>,
    ) -> Result<ThreadRecord, StoreError> {
        self.create_chat_locked(input, role, messages, false, now)
    }

    pub(super) fn create_chat_locked(
        &self,
        input: NewThread,
        role: Option<String>,
        messages: Vec<ThreadMessage>,
        mut pending_title: bool,
        now: DateTime<Utc>,
    ) -> Result<ThreadRecord, StoreError> {
        let explicit_id = input.id.is_some();
        let id = match input.id {
            Some(id) => {
                validate_id(&id)?;
                id
            }
            None => generate_id("thr")?,
        };
        let path = self.thread_path(&id)?;
        if crate::storage::regular_exists_no_follow(&path)? {
            return Err(StoreError::AlreadyExists(format!("thread {id}")));
        }
        self.check_not_deleting(&id)?;
        let mut title = validate_title(&input.title)?;
        if pending_title && messages.len() == 1 {
            pending_title = false;
            Self::resolve_placeholder(&mut title, &messages[0]);
        }
        let provider = validate_thread_provider_name(&input.provider)?;
        validate_model(&input.model)?;
        if let Some(project_id) = input.project_id.as_deref() {
            validate_project_id(project_id)?;
        }
        if explicit_id {
            self.ensure_no_delegate_history(&id)?;
        }
        verify_dir_no_reparse(&self.clear_events_dir)?;
        self.remove_native_bookmarks(&id)?;
        // Drop orphaned clear state left by an earlier thread with this ID.
        for orphan in [
            self.clear_events_path(&id)?,
            self.pending_clear_events_path(&id)?,
            self.pre_clear_log_path(&id),
            self.permission_ceiling_path(&id)?,
        ] {
            if crate::storage::regular_exists_no_follow(&orphan)? {
                crate::storage::remove_if_present(&orphan)?;
            }
        }
        let stamp = now.to_rfc3339();
        let record = ThreadRecord {
            id,
            pending_title,
            title,
            provider,
            model: input.model,
            created_at: stamp.clone(),
            updated_at: stamp,
            messages,
            clear_events: Vec::new(),
            project_id: input.project_id,
            role,
            pinned: false,
            settled: false,
            starred: false,
            archived: false,
        };
        self.initialize_log(&record)?;
        self.write_default_permission_ceiling(&record.id)?;
        Ok(record)
    }

    fn ensure_project_thread_locked(
        &self,
        project_id: &str,
        title: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<ThreadRecord, StoreError> {
        let id = canonical_project_thread_id(project_id)?;
        let path = self.thread_path(&id)?;
        if crate::storage::regular_exists_no_follow(&path)? {
            let existing = self.load_thread(&id, &path)?;
            if existing.project_id.as_deref() != Some(project_id)
                || existing.role.as_deref() != Some(PROJECT_FEED_ROLE)
            {
                return Err(StoreError::AlreadyExists(format!(
                    "thread {id} already exists for a different project"
                )));
            }
            return Ok(existing);
        }
        self.check_not_deleting(&id)?;
        let resolved_title = match title {
            Some(raw) => validate_title(raw)?,
            None => format!("Project: {project_id}"),
        };
        self.ensure_no_delegate_history(&id)?;
        verify_dir_no_reparse(&self.clear_events_dir)?;
        for orphan in [
            self.clear_events_path(&id)?,
            self.pending_clear_events_path(&id)?,
            self.pre_clear_log_path(&id),
            self.permission_ceiling_path(&id)?,
        ] {
            if crate::storage::regular_exists_no_follow(&orphan)? {
                crate::storage::remove_if_present(&orphan)?;
            }
        }
        self.remove_native_bookmarks(&id)?;
        let stamp = now.to_rfc3339();
        let record = ThreadRecord {
            id,
            pending_title: false,
            title: resolved_title,
            provider: MAIN_ORCHESTRATOR_PROVIDER.to_owned(),
            model: PROJECT_FEED_MODEL.to_owned(),
            created_at: stamp.clone(),
            updated_at: stamp,
            messages: Vec::new(),
            clear_events: Vec::new(),
            project_id: Some(project_id.to_owned()),
            role: Some(PROJECT_FEED_ROLE.to_owned()),
            pinned: false,
            settled: false,
            starred: false,
            archived: false,
        };
        self.initialize_log(&record)?;
        self.write_default_permission_ceiling(&record.id)?;
        Ok(record)
    }

    /// Idempotently find or create the single canonical output thread for `project_id`.
    ///
    /// Uses `role = "project_feed"` and `provider = "main_orchestrator"` so the single
    /// Main Orchestrator routes updates/results into project-associated threads without
    /// spawning per-project agents.
    pub fn ensure_project_thread(
        &self,
        project_id: &str,
        title: Option<&str>,
    ) -> Result<ThreadRecord, StoreError> {
        self.ensure_project_thread_at(project_id, title, Utc::now())
    }

    /// Deterministic-clock variant of [`Self::ensure_project_thread`].
    pub fn ensure_project_thread_at(
        &self,
        project_id: &str,
        title: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<ThreadRecord, StoreError> {
        validate_project_id(project_id)?;
        let _guard = self.thread_lock()?;
        self.ensure_project_thread_locked(project_id, title, now)
    }

    /// Filter persisted threads by `project_id`, sorted newest-updated first (ties by ID ascending).
    /// Fails closed if `project_id` is invalid or any persisted thread file is corrupt.
    pub fn list_by_project(
        &self,
        project_id: &str,
        limit: Option<usize>,
    ) -> Result<Vec<ThreadRecord>, StoreError> {
        validate_project_id(project_id)?;
        self.list_page(Some(project_id), None, limit)
    }

    /// Atomically append a project-scoped output entry from the Main Orchestrator into
    /// the canonical output thread for `project_id` (creating the thread if needed).
    pub fn append_project_output(
        &self,
        project_id: &str,
        kind: &str,
        content: &str,
        metadata: Option<serde_json::Value>,
    ) -> Result<(ThreadMessage, ThreadRecord), StoreError> {
        self.append_project_output_at(project_id, kind, content, metadata, Utc::now())
    }

    /// Deterministic-clock variant of [`Self::append_project_output`].
    pub fn append_project_output_at(
        &self,
        project_id: &str,
        kind: &str,
        content: &str,
        metadata: Option<serde_json::Value>,
        now: DateTime<Utc>,
    ) -> Result<(ThreadMessage, ThreadRecord), StoreError> {
        validate_project_id(project_id)?;
        validate_output_kind(kind)?;
        if content.is_empty() || content.len() > MAX_MESSAGE_CONTENT_BYTES {
            return Err(StoreError::InvalidInput(
                "message content must be 1..=131072 bytes".into(),
            ));
        }
        if let Some(ref meta) = metadata {
            validate_message_metadata(meta)?;
        }
        let msg_id = generate_id("msg")?;
        let _guard = self.thread_lock()?;
        let thread = self.ensure_project_thread_locked(project_id, None, now)?;
        self.append_message_locked(
            &thread.id,
            msg_id,
            "assistant".to_owned(),
            content.to_owned(),
            None,
            false,
            Some(kind.to_owned()),
            metadata,
            now,
        )
    }

    /// Read the server-owned permission ceiling for an existing parent thread.
    /// Missing or malformed state is an error so delegation fails closed.
    pub fn permission_ceiling(&self, id: &str) -> Result<String, StoreError> {
        self.locked_permission_ceiling(id).map(|(_, mode)| mode)
    }

    pub(crate) fn locked_permission_ceiling(&self, id: &str) -> Result<(File, String), StoreError> {
        let guard = self.thread_lock()?;
        self.load_thread(id, &self.thread_path(id)?)?;
        let path = self.permission_ceiling_path(id)?;
        let bytes = read(&path, 64 * 1024).map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => {
                StoreError::Corrupt("parent permission ceiling is missing".into())
            }
            io::ErrorKind::InvalidData => StoreError::Corrupt(error.to_string()),
            _ => StoreError::Io(error),
        })?;
        let stored: StoredPermissionCeiling = parse_strict_record(&bytes, 64 * 1024)?;
        if stored.schema_version != STORE_SCHEMA_VERSION {
            return Err(StoreError::Corrupt(format!(
                "unsupported permission ceiling schema_version {}",
                stored.schema_version
            )));
        }
        Ok((guard, stored.permission_ceiling))
    }

    /// Fetch one persisted thread by ID. Fails closed on malformed JSON or unsafe IDs.
    pub fn get_thread(&self, id: &str) -> Result<ThreadRecord, StoreError> {
        let path = self.thread_path(id)?;
        let _guard = self.thread_lock()?;
        self.load_thread(id, &path)
    }

    /// List all persisted threads, sorted newest-updated first (ties broken by ID ascending).
    /// Fails closed if any persisted thread file is malformed or has an unsupported schema version.
    pub fn list_threads(&self) -> Result<Vec<ThreadRecord>, StoreError> {
        self.list_page(None, None, None)
    }

    /// Atomically update organization metadata without rewriting the transcript.
    pub fn patch_thread(&self, id: &str, patch: ThreadPatch) -> Result<ThreadRecord, StoreError> {
        if patch.archived == Some(true) {
            Self::ensure_removable(id)?;
        }
        let path = self.thread_path(id)?;
        let _guard = self.thread_lock()?;
        let (mut thread, _) = self.read_thread_record(id, &path)?;
        let mut preferences = self.read_preferences(id)?;
        if patch.title.is_none() && patch.pinned.is_none() && patch.starred.is_none() && patch.archived.is_none()
            && patch.settled.is_none() && patch.provider.is_none() && patch.model.is_none()
        {
            return Err(StoreError::InvalidInput("at least one thread field is required".into()));
        }
        if patch.provider.is_some() || patch.model.is_some() {
            let raw = patch.provider.as_deref().unwrap_or(&thread.provider);
            let provider = if raw.trim().eq_ignore_ascii_case("anthropic") {
                "claude".to_owned()
            } else {
                validate_thread_provider_name(raw)?
            };
            let model = patch.model.as_ref().unwrap_or(&thread.model);
            validate_model(model)?;
            let family = crate::web_host_routes::infer_provider_from_model(model);
            if family.map(|p| if p == "gemini" { "agy" } else { p }) != Some(provider.as_str()) {
                return Err(StoreError::InvalidInput("provider/model mismatch".into()));
            }
            if provider == "claude" {
                use crate::dispatch_eval::ml_isolation::marker;
                let excluded = super::ThreadKey::parse(id)
                    .ok().and_then(|key| self.thread_profile(&key).ok())
                    .is_none_or(|p| p.bindings.ml_claude_excluded == Some(true))
                    || marker(&thread.title) || patch.title.as_deref().is_some_and(marker)
                    || self.load_thread_state(id, &path).map_or(true, |(full, _)|
                        full.messages.iter().any(|m| marker(&m.content)))
                    || crate::wake_inbox::WakeInbox::pending_ml_for_thread(self.state_dir(), id)
                        .unwrap_or(true);
                if excluded {
                    return Err(StoreError::AlreadyExists("claude_ml_context_excluded".into()));
                }
            }
            thread.model = model.clone();
            thread.provider = provider;
            preferences.provider = Some(thread.provider.clone());
            preferences.model = Some(thread.model.clone());
        }
        if let Some(title) = patch.title {
            thread.title = validate_title(&title)?;
            thread.pending_title = false;
            preferences.title = Some(thread.title.clone());
        }
        preferences.pinned = patch.pinned.unwrap_or(preferences.pinned);
        preferences.settled_override = patch.settled.unwrap_or(preferences.settled_override);
        preferences.starred = patch.starred.unwrap_or(preferences.starred);
        preferences.archived = patch.archived.unwrap_or(preferences.archived);
        if preferences.archived {
            crate::project_memory::Store::new(self.state_dir()).archive_task(id)
                .map_err(|_| io::Error::other("task archive unavailable"))?;
        }
        let bytes = serde_json::to_vec(&preferences).map_err(io::Error::other)?;
        atomic(&self.preferences_path(id), &bytes, None)?;
        thread.pinned = preferences.pinned;
        thread.settled = preferences.settled_override;
        thread.starred = preferences.starred;
        thread.archived = preferences.archived;
        thread.messages.clear();
        Ok(thread)
    }

    /// Remove one thread and its transcript under the same lock used by append and clear.
    /// Rename metadata first so a failed or interrupted cleanup cannot expose a partial record.
    pub fn delete_thread(&self, id: &str) -> Result<(), StoreError> {
        self.delete_with_unlink(id, false, || Ok(()))
    }

    fn check_not_deleting(&self, id: &str) -> Result<(), StoreError> {
        if crate::storage::regular_exists_no_follow(&self.deleting_thread_path(id))? {
            return Err(StoreError::AlreadyExists(format!("pending thread deletion {id}")));
        }
        Ok(())
    }

    /// The caller holds the project writer lock before entering this method.
    /// Never reuse a pending ID until its references and logs are both gone.
    pub(crate) fn delete_with_unlink(
        &self,
        id: &str,
        has_reference: bool,
        unlink: impl FnOnce() -> io::Result<()>,
    ) -> Result<(), StoreError> {
        Self::ensure_removable(id)?;
        let path = self.thread_path(id)?;
        let _guard = self.thread_lock()?;
        let deleting = self.deleting_thread_path(id);
        if !crate::storage::regular_exists_no_follow(&deleting)? {
            let present = crate::storage::regular_exists_no_follow(&path)?;
            if !present && !has_reference {
                return Err(StoreError::NotFound(format!("thread {id}")));
            }
            if self.list_delegates()?.iter().any(|run| {
                run.parent_thread_id == id && !run.state.is_terminal()
            }) {
                return Err(StoreError::AlreadyExists("thread has active delegates".into()));
            }
            if !present {
                // Repair only the stale references left by an earlier daemon.
                return unlink().map_err(StoreError::Io);
            }
            fs::rename(path, &deleting)?;
        }
        unlink()?;
        self.finish_pending_delete(id)
    }

    fn finish_pending_delete(&self, id: &str) -> Result<(), StoreError> {
        let deleting = self.deleting_thread_path(id);
        if crate::storage::regular_exists_no_follow(&deleting)? {
            self.forget_log(id);
            self.remove_native_bookmarks(id)?;
            for path in [
                self.messages_path(id),
                self.clear_events_path(id)?,
                self.pending_clear_events_path(id)?,
                self.projection_pending_path(id),
                self.pre_clear_log_path(id),
                self.permission_ceiling_path(id)?,
                self.preferences_path(id),
                self.thread_restore_lock_path(id),
                deleting,
            ] {
                crate::storage::remove_if_present(&path)?;
            }
        }
        Ok(())
    }

    /// The one writer of a delegate envelope. Callers serialize on `thread_lock`.
    pub(super) fn write_stored(&self, path: &Path, envelope: &super::model::StoredDelegate) -> Result<(), StoreError> {
        let bytes = serde_json::to_vec(envelope)
            .map_err(|e| StoreError::Io(io::Error::other(e.to_string())))?;
        if bytes.len() > super::model::MAX_DELEGATE_FILE_BYTES {
            return Err(StoreError::InvalidInput(
                "delegate record exceeds maximum storage size".into(),
            ));
        }
        atomic(path, &bytes, None)?;
        Ok(())
    }
}
