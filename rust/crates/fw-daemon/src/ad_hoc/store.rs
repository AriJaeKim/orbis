impl AdHocStore {
    /// Create a store rooted at `<state_dir>/adhoc-threads.json`.
    #[must_use]
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            state_dir: state_dir.into(),
            lock: Arc::new(Mutex::new(())),
            active_workers: Arc::new(AtomicUsize::new(0)),
            live: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// Directory containing `adhoc-threads.json`.
    #[must_use]
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// Path to `<state_dir>/adhoc-threads.json`.
    #[must_use]
    pub fn store_path(&self) -> PathBuf {
        self.state_dir.join(ADHOC_THREADS_FILE_NAME)
    }

    /// Number of detached background worker threads currently executing in this process.
    #[must_use]
    pub fn active_workers(&self) -> usize {
        self.active_workers.load(Ordering::Acquire)
    }

    fn read_unlocked(&self) -> Result<AdHocStoreFile, AdHocError> {
        verify_dir_no_reparse(&self.state_dir)
            .map_err(|e| AdHocError::StoreUnavailable(e.to_string()))?;
        let path = self.store_path();
        if !regular_exists_no_follow(&path)
            .map_err(|e| AdHocError::StoreUnavailable(e.to_string()))?
        {
            return Ok(AdHocStoreFile::default());
        }
        let raw = read(&path, MAX_ADHOC_FILE_BYTES)
            .map_err(|e| AdHocError::StoreUnavailable(e.to_string()))?;
        let limits = Limits {
            max_bytes: MAX_ADHOC_FILE_BYTES,
            ..Limits::default()
        };
        let value = parse_strict(&raw, limits)
            .map_err(|e| AdHocError::StoreUnavailable(format!("invalid json: {e}")))?;
        let file: AdHocStoreFile = serde_json::from_value(value)
            .map_err(|e| AdHocError::StoreUnavailable(format!("schema mismatch: {e}")))?;
        if file.schema_version != ADHOC_SCHEMA_VERSION {
            return Err(AdHocError::StoreUnavailable(format!(
                "unsupported schema_version {}",
                file.schema_version
            )));
        }
        Ok(file)
    }

    /// Fail `running` records no live worker in this process owns (daemon restart, lost finalize),
    /// so they never stay `running` forever, refuse dismissal and hold capacity.
    fn load_reconciled(&self) -> Result<AdHocStoreFile, AdHocError> {
        let mut file = self.read_unlocked()?;
        let now_ms = Utc::now().timestamp_millis();
        let mut changed = false;
        {
            let live = self
                .live
                .lock()
                .map_err(|_| AdHocError::StoreUnavailable("live mutex poisoned".to_owned()))?;
            for rec in file
                .threads
                .iter_mut()
                .filter(|rec| rec.status == AdHocStatus::Running && !live.contains(&rec.id))
            {
                rec.status = AdHocStatus::Failed;
                rec.error = Some(ADHOC_INTERRUPTED_ERROR.to_owned());
                rec.updated_at_ms = now_ms;
                rec.finished_at_ms = Some(now_ms);
                rec.duration_ms = u64::try_from(now_ms.saturating_sub(rec.created_at_ms)).ok();
                changed = true;
            }
        }
        if changed {
            self.write_unlocked(&file)?;
        }
        Ok(file)
    }

    fn write_unlocked(&self, file: &AdHocStoreFile) -> Result<(), AdHocError> {
        ensure_dir_no_reparse(&self.state_dir)
            .map_err(|e| AdHocError::StoreUnavailable(e.to_string()))?;
        let bytes = serde_json::to_vec_pretty(file)
            .map_err(|e| AdHocError::StoreUnavailable(e.to_string()))?;
        atomic(&self.store_path(), &bytes, None)
            .map_err(|e| AdHocError::StoreUnavailable(e.to_string()))
    }

    /// List detached Ad-Hoc threads (newest first), optionally filtered by `project` and `status`.
    pub fn list(
        &self,
        project: Option<&str>,
        status: Option<AdHocStatus>,
    ) -> Result<(Vec<AdHocThreadRecord>, AdHocCounts), AdHocError> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| AdHocError::StoreUnavailable("store mutex poisoned".to_owned()))?;
        let file = self.load_reconciled()?;
        let mut filtered: Vec<AdHocThreadRecord> = file
            .threads
            .into_iter()
            .filter(|item| project.is_none_or(|p| item.project.as_deref() == Some(p)))
            .filter(|item| status.is_none_or(|s| item.status == s))
            .collect();
        filtered.sort_by(|a, b| {
            b.created_at_ms
                .cmp(&a.created_at_ms)
                .then_with(|| a.id.cmp(&b.id))
        });
        let counts = counts_for(&filtered);
        Ok((filtered, counts))
    }

    /// Fetch a single detached Ad-Hoc thread record by ID.
    pub fn get(&self, id: &str) -> Result<AdHocThreadRecord, AdHocError> {
        if !validate_adhoc_id(id) {
            return Err(AdHocError::InvalidInput("invalid_adhoc_id"));
        }
        let _guard = self
            .lock
            .lock()
            .map_err(|_| AdHocError::StoreUnavailable("store mutex poisoned".to_owned()))?;
        let file = self.load_reconciled()?;
        file.threads
            .into_iter()
            .find(|item| item.id == id)
            .ok_or(AdHocError::NotFound)
    }

    /// Dismiss a finished (`completed` or `failed`) detached Ad-Hoc thread record.
    pub fn dismiss(&self, id: &str) -> Result<(), AdHocError> {
        if !validate_adhoc_id(id) {
            return Err(AdHocError::InvalidInput("invalid_adhoc_id"));
        }
        let _guard = self
            .lock
            .lock()
            .map_err(|_| AdHocError::StoreUnavailable("store mutex poisoned".to_owned()))?;
        let mut file = self.load_reconciled()?;
        let Some(pos) = file.threads.iter().position(|item| item.id == id) else {
            return Err(AdHocError::NotFound);
        };
        if !file.threads[pos].status.is_terminal() {
            return Err(AdHocError::StillRunning);
        }
        file.threads.remove(pos);
        self.write_unlocked(&file)
    }

    fn insert_running(&self, record: AdHocThreadRecord) -> Result<AdHocThreadRecord, AdHocError> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| AdHocError::StoreUnavailable("store mutex poisoned".to_owned()))?;
        let mut file = self.load_reconciled()?;
        if file.threads.len() >= MAX_ADHOC_THREADS {
            // Evict the oldest terminal record; fail closed if all slots are still running.
            if let Some(evict_idx) = file
                .threads
                .iter()
                .enumerate()
                .filter(|(_, item)| item.status.is_terminal())
                .min_by_key(|(_, item)| item.updated_at_ms)
                .map(|(idx, _)| idx)
            {
                file.threads.remove(evict_idx);
            } else {
                return Err(AdHocError::CapacityFull);
            }
        }
        file.threads.push(record.clone());
        self.write_unlocked(&file)?;
        Ok(record)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "each argument is one field of the finished run record"
    )]
    fn finalize_record(
        &self,
        id: &str,
        status: AdHocStatus,
        provider: Option<String>,
        model: Option<String>,
        reply: Option<String>,
        error_msg: Option<String>,
        duration_ms: u64,
    ) {
        let Ok(_guard) = self.lock.lock() else {
            return;
        };
        let Ok(mut file) = self.read_unlocked() else {
            return;
        };
        let now_ms = Utc::now().timestamp_millis();
        if let Some(rec) = file.threads.iter_mut().find(|item| item.id == id) {
            rec.status = status;
            if let Some(p) = provider {
                rec.provider = p;
            }
            if let Some(m) = model {
                rec.model = Some(m);
            }
            rec.reply = reply.map(|r| bound_redacted(&r, MAX_ADHOC_REPLY_CHARS));
            rec.error = error_msg.map(|e| bound_redacted(&e, MAX_ADHOC_ERROR_CHARS));
            rec.updated_at_ms = now_ms;
            rec.finished_at_ms = Some(now_ms);
            rec.duration_ms = Some(duration_ms);
            let _ = self.write_unlocked(&file);
        }
    }

    fn try_reserve_worker_slot(&self) -> Result<ActiveWorkerGuard, AdHocError> {
        let mut current = self.active_workers.load(Ordering::Acquire);
        loop {
            if current >= MAX_ADHOC_CONCURRENT {
                return Err(AdHocError::ConcurrencyLimit);
            }
            match self.active_workers.compare_exchange(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Ok(ActiveWorkerGuard {
                        counter: Arc::clone(&self.active_workers),
                        live: Arc::clone(&self.live),
                        id: None,
                    });
                }
                Err(actual) => current = actual,
            }
        }
    }

    /// Validate input, persist a `running` detached record, and spawn a background worker thread.
    pub fn spawn_detached(
        &self,
        req: AdHocCreateRequest,
        snap: &Snapshot<'_>,
        config: Option<&WebHostConfig>,
        auto_policy: Option<&AutoPolicyStore>,
        provider_eval: Option<&ProviderEvalStore>,
        now: DateTime<Utc>,
    ) -> Result<AdHocThreadRecord, AdHocError> {
        self.spawn_tracked(
            req,
            snap,
            config,
            auto_policy,
            provider_eval,
            now,
            &mut false,
        )
    }
}
