use super::*;

/// Thread-safe, atomically persisted store backed by `<state_dir>/feature-requests.json`.
#[derive(Debug)]
pub struct FeatureRequestStore {
    state_dir: PathBuf,
    lock: Mutex<()>,
}

impl FeatureRequestStore {
    /// Construct a store rooted at `state_dir`.
    pub fn new(state_dir: impl AsRef<Path>) -> Self {
        Self {
            state_dir: state_dir.as_ref().to_path_buf(),
            lock: Mutex::new(()),
        }
    }

    /// Path to the backing `<state_dir>/feature-requests.json` file.
    pub fn path(&self) -> PathBuf {
        self.state_dir.join(FEATURE_REQUESTS_FILE)
    }

    fn load_locked(&self) -> Result<Vec<FeatureRequestRecord>, FeatureRequestError> {
        verify_dir_no_reparse(&self.state_dir).map_err(|e| {
            FeatureRequestError::StoreUnavailable(format!("invalid state directory: {e}"))
        })?;
        let path = self.path();
        let exists = regular_exists_no_follow(&path).map_err(|e| {
            FeatureRequestError::StoreUnavailable(format!("unreadable store path: {e}"))
        })?;
        if !exists {
            return Ok(Vec::new());
        }
        let bytes = read(&path, MAX_STORE_FILE_BYTES).map_err(|e| {
            FeatureRequestError::StoreUnavailable(format!("failed reading store: {e}"))
        })?;
        let limits = Limits {
            max_bytes: MAX_STORE_FILE_BYTES,
            ..Limits::default()
        };
        let value = parse_strict(&bytes, limits).map_err(|e| {
            FeatureRequestError::StoreUnavailable(format!("corrupt store JSON: {e}"))
        })?;
        let persisted: PersistedFeatureRequests = serde_json::from_value(value).map_err(|e| {
            FeatureRequestError::StoreUnavailable(format!("corrupt store schema: {e}"))
        })?;
        if persisted.schema_version != FEATURE_REQUESTS_SCHEMA_VERSION {
            return Err(FeatureRequestError::StoreUnavailable(format!(
                "unsupported schema_version: {}",
                persisted.schema_version
            )));
        }
        if persisted.items.len() > MAX_FEATURE_REQUESTS {
            return Err(FeatureRequestError::StoreUnavailable(format!(
                "store item count {} exceeds limit {MAX_FEATURE_REQUESTS}",
                persisted.items.len()
            )));
        }
        let mut seen_ids = HashSet::with_capacity(persisted.items.len());
        for item in &persisted.items {
            validate_record(item).map_err(|e| {
                FeatureRequestError::StoreUnavailable(format!("corrupt store record: {e}"))
            })?;
            if !seen_ids.insert(item.id.as_str()) {
                return Err(FeatureRequestError::StoreUnavailable(format!(
                    "duplicate feature request id in store: {}",
                    item.id
                )));
            }
        }
        Ok(persisted.items)
    }

    fn persist_locked(&self, items: &[FeatureRequestRecord]) -> Result<(), FeatureRequestError> {
        ensure_dir_no_reparse(&self.state_dir).map_err(|e| {
            FeatureRequestError::StoreUnavailable(format!("state directory unavailable: {e}"))
        })?;
        let payload = PersistedFeatureRequests {
            schema_version: FEATURE_REQUESTS_SCHEMA_VERSION,
            items: items.to_vec(),
        };
        let bytes = serde_json::to_vec_pretty(&payload).map_err(|e| {
            FeatureRequestError::StoreUnavailable(format!("serialize store failed: {e}"))
        })?;
        atomic(&self.path(), &bytes, None).map_err(|e| {
            FeatureRequestError::StoreUnavailable(format!("atomic store write failed: {e}"))
        })
    }

    /// List feature requests optionally filtered by `project_id` and/or `status`.
    ///
    /// `counts` summarizes all items matching `project_id` (or all items when
    /// `project_id` is `None`), while `items` additionally applies `status`.
    pub fn list(
        &self,
        project_id: Option<&str>,
        status: Option<FeatureRequestStatus>,
    ) -> Result<FeatureRequestList, FeatureRequestError> {
        self.list_filtered(project_id, status, false)
    }

    /// List only actionable ready-frontier feature requests: items whose status is
    /// `queued` or `triaged` and whose `depends_on` targets all exist with status `done`.
    pub fn list_ready(
        &self,
        project_id: Option<&str>,
        status: Option<FeatureRequestStatus>,
    ) -> Result<FeatureRequestList, FeatureRequestError> {
        self.list_filtered(project_id, status, true)
    }

    fn list_filtered(
        &self,
        project_id: Option<&str>,
        status: Option<FeatureRequestStatus>,
        ready_only: bool,
    ) -> Result<FeatureRequestList, FeatureRequestError> {
        let project_filter = match project_id {
            Some(pid) => Some(validate_project_id(pid)?),
            None => None,
        };
        let _guard = self
            .lock
            .lock()
            .map_err(|_| FeatureRequestError::StoreUnavailable("store lock poisoned".into()))?;
        let all = self.load_locked()?;
        let done_ids: HashSet<&str> = all
            .iter()
            .filter(|it| it.status == FeatureRequestStatus::Done)
            .map(|it| it.id.as_str())
            .collect();
        let mut counts = FeatureRequestCounts::default();
        let mut items = Vec::new();
        for item in &all {
            if let Some(ref pid) = project_filter
                && &item.project_id != pid
            {
                continue;
            }
            counts.record(item.status);
            if let Some(st) = status
                && item.status != st
            {
                continue;
            }
            if ready_only {
                let actionable = matches!(
                    item.status,
                    FeatureRequestStatus::Queued | FeatureRequestStatus::Triaged
                );
                let unblocked = item
                    .depends_on
                    .iter()
                    .all(|dep| done_ids.contains(dep.as_str()));
                if !actionable || !unblocked {
                    continue;
                }
            }
            items.push(item.clone());
        }
        Ok(FeatureRequestList { items, counts })
    }

    /// Validate and atomically persist a new feature request.
    pub fn create(
        &self,
        req: CreateFeatureRequest,
        now_ms: i64,
    ) -> Result<FeatureRequestRecord, FeatureRequestError> {
        if let Some(ref id) = req.id {
            validate_id(id)?;
        }
        let project_id = validate_project_id(&req.project_id)?;
        let prompt = validate_prompt(&req.prompt)?;
        let source = validate_optional_label(req.source.as_deref(), "source", MAX_SOURCE_LEN)?;
        let target_thread_id = validate_optional_label(
            req.target_thread_id.as_deref(),
            "target_thread_id",
            MAX_THREAD_ID_LEN,
        )?;

        let _guard = self
            .lock
            .lock()
            .map_err(|_| FeatureRequestError::StoreUnavailable("store lock poisoned".into()))?;
        let mut items = self.load_locked()?;
        if items.len() >= MAX_FEATURE_REQUESTS {
            return Err(FeatureRequestError::CapacityExceeded);
        }
        let id = match req.id {
            Some(id) => {
                if items.iter().any(|item| item.id == id) {
                    return Err(FeatureRequestError::AlreadyExists(id));
                }
                id
            }
            None => generate_id(&items)?,
        };
        let depends_on = validate_depends_on(Some(&id), &req.depends_on)?;
        for dep in &depends_on {
            if !items.iter().any(|item| item.id == *dep) {
                return Err(FeatureRequestError::InvalidInput(format!(
                    "unknown dependency id: {dep}"
                )));
            }
        }
        let record = FeatureRequestRecord {
            id,
            project_id,
            prompt,
            status: req.status.unwrap_or_default(),
            priority: req.priority.unwrap_or_default(),
            source,
            target_thread_id,
            depends_on,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        items.push(record.clone());
        check_dag_acyclic(&items)?;
        self.persist_locked(&items)?;
        Ok(record)
    }

    /// Update an existing feature request by `id` and persist atomically.
    pub fn update(
        &self,
        id: &str,
        patch: FeatureRequestPatch,
        now_ms: i64,
    ) -> Result<FeatureRequestRecord, FeatureRequestError> {
        validate_id(id)?;
        if patch.is_empty() {
            return Err(FeatureRequestError::InvalidInput(
                "patch must specify at least one field".into(),
            ));
        }
        let prompt = match patch.prompt.as_deref() {
            Some(raw) => Some(validate_prompt(raw)?),
            None => None,
        };
        let target_thread_id = match &patch.target_thread_id {
            Some(Some(raw)) => Some(Some(
                validate_optional_label(Some(raw), "target_thread_id", MAX_THREAD_ID_LEN)?
                    .expect("Some input yields Some output"),
            )),
            Some(None) => Some(None),
            None => None,
        };

        let depends_on = match &patch.depends_on {
            Some(raw) => Some(validate_depends_on(Some(id), raw)?),
            None => None,
        };

        let _guard = self
            .lock
            .lock()
            .map_err(|_| FeatureRequestError::StoreUnavailable("store lock poisoned".into()))?;
        let mut items = self.load_locked()?;
        if let Some(ref deps) = depends_on {
            for dep in deps {
                if !items.iter().any(|item| item.id == *dep) {
                    return Err(FeatureRequestError::InvalidInput(format!(
                        "unknown dependency id: {dep}"
                    )));
                }
            }
        }
        let Some(pos) = items.iter().position(|item| item.id == id) else {
            return Err(FeatureRequestError::NotFound(id.to_owned()));
        };
        if let Some(status) = patch.status {
            items[pos].status = status;
        }
        if let Some(priority) = patch.priority {
            items[pos].priority = priority;
        }
        if let Some(prompt) = prompt {
            items[pos].prompt = prompt;
        }
        if let Some(target_thread_id) = target_thread_id {
            items[pos].target_thread_id = target_thread_id;
        }
        if let Some(deps) = depends_on {
            items[pos].depends_on = deps;
        }
        items[pos].updated_at_ms = now_ms;
        check_dag_acyclic(&items)?;
        let updated = items[pos].clone();
        self.persist_locked(&items)?;
        Ok(updated)
    }

    /// Delete an existing feature request by `id` and persist atomically.
    pub fn delete(&self, id: &str) -> Result<FeatureRequestRecord, FeatureRequestError> {
        validate_id(id)?;
        let _guard = self
            .lock
            .lock()
            .map_err(|_| FeatureRequestError::StoreUnavailable("store lock poisoned".into()))?;
        let mut items = self.load_locked()?;
        let Some(idx) = items.iter().position(|item| item.id == id) else {
            return Err(FeatureRequestError::NotFound(id.to_owned()));
        };
        let removed = items.remove(idx);
        self.persist_locked(&items)?;
        Ok(removed)
    }

    /// Atomically select the highest-priority `queued` item whose `depends_on` are all
    /// `done` (and not in `skip_ids`), transition it to `dispatched`, and persist.
    pub fn claim_next_queued(
        &self,
        now_ms: i64,
        skip_ids: &HashSet<String>,
    ) -> Result<Option<FeatureRequestRecord>, FeatureRequestError> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| FeatureRequestError::StoreUnavailable("store lock poisoned".into()))?;
        let mut items = self.load_locked()?;
        let done_ids: HashSet<&str> = items
            .iter()
            .filter(|it| it.status == FeatureRequestStatus::Done)
            .map(|it| it.id.as_str())
            .collect();
        let best_idx = items
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                item.status == FeatureRequestStatus::Queued
                    && !skip_ids.contains(&item.id)
                    && item
                        .depends_on
                        .iter()
                        .all(|dep| done_ids.contains(dep.as_str()))
            })
            .max_by_key(|(idx, item)| {
                (
                    item.priority.rank(),
                    Reverse(item.created_at_ms),
                    Reverse(*idx),
                )
            })
            .map(|(idx, _)| idx);
        let Some(pos) = best_idx else {
            return Ok(None);
        };
        items[pos].status = FeatureRequestStatus::Dispatched;
        items[pos].updated_at_ms = now_ms;
        let claimed = items[pos].clone();
        self.persist_locked(&items)?;
        Ok(Some(claimed))
    }

    /// A failed dispatch must not requeue a request parked while the sink ran.
    pub(super) fn rollback_claim(
        &self,
        claimed: &FeatureRequestRecord,
    ) -> Result<(), FeatureRequestError> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| FeatureRequestError::StoreUnavailable("store lock poisoned".into()))?;
        let mut items = self.load_locked()?;
        if let Some(item) = items.iter_mut().find(|item| {
            item.id == claimed.id
                && item.created_at_ms == claimed.created_at_ms
                && item.status == FeatureRequestStatus::Dispatched
        }) {
            item.status = FeatureRequestStatus::Queued;
            self.persist_locked(&items)?;
        }
        Ok(())
    }
}
