#![forbid(unsafe_code)]

use fw_contract::delegation_contract::{CapabilityGrant, ExecutionRole, MAX_DELEGATION_DEPTH};
use super::{
    model::{
        DelegateLineage, DelegateRun, DelegateState, LoadedDelegate, MAX_DELEGATE_FILE_BYTES,
        MAX_SUMMARY_BYTES, NewDelegate, STORE_SCHEMA_VERSION, StoreError, StoredDelegate,
    },
    store::ThreadStore,
    validation::{
        generate_id, parse_strict_record, validate_id, validate_model, validate_provider_name,
        validate_timestamp, validate_worktree,
    },
};
use crate::storage::{read, verify_dir_no_reparse};
use chrono::{DateTime, Utc};
use std::{
    collections::HashMap,
    fs, io,
    path::Path,
    sync::{Arc, PoisonError, RwLock},
};

// Bound both the number of retained runs and their serialized payload.
const MAX_CACHED_RUNS: usize = 16_384;
const MAX_CACHED_BYTES: usize = 64 * 1024 * 1024;

/// Polls share one immutable listing. A finished scan swaps in the next one.
#[derive(Debug, Clone, Default)]
pub(super) struct DelegateCache(Arc<RwLock<Arc<Listing>>>);

impl DelegateCache {
    fn snapshot(&self) -> Arc<Listing> {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn swap(&self, next: Listing) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(next);
    }

    #[cfg(test)]
    pub(super) fn lock(
        &self,
    ) -> std::sync::LockResult<std::sync::RwLockReadGuard<'_, Arc<Listing>>> {
        self.0.read()
    }
}
#[derive(Default)]
pub(super) struct Listing {
    entries: HashMap<String, (blake3::Hash, Arc<DelegateRun>)>,
    #[cfg(test)]
    pub(super) hits: usize,
}

impl std::fmt::Debug for Listing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Listing").field("entries", &self.entries.len()).finish()
    }
}

fn delegate_error(expected_id: &str, e: io::Error) -> StoreError {
    match e.kind() {
        io::ErrorKind::NotFound => StoreError::NotFound(format!("delegate {expected_id}")),
        io::ErrorKind::InvalidData => StoreError::Corrupt(e.to_string()),
        _ => StoreError::Io(e),
    }
}

impl ThreadStore {
    /// Mark a terminal run's completion as still owed, as a crash before
    /// acknowledgement leaves it.
    #[cfg(test)]
    pub(crate) fn set_delivery_pending_for_test(&self, id: &str) {
        let run = self.get_delegate(id).unwrap();
        self.write_delegate(&run, true).unwrap();
    }

    pub(super) fn write_delegate(
        &self,
        delegate: &DelegateRun,
        pending_delivery: bool,
    ) -> Result<(), StoreError> {
        let path = self.delegate_path(&delegate.id)?;
        // Keep the launch disposition and cancel intent across delivery acknowledgements.
        let (cancel_intent, failed_to_start, awaiting_launch) = match self.read_delegate_file(&delegate.id, &path) {
            Ok(stored) => (stored.cancel_intent, stored.failed_to_start, stored.awaiting_launch),
            Err(StoreError::NotFound(_)) => (None, false, false),
            Err(error) => return Err(error),
        };
        let mut stored = StoredDelegate::from_run(delegate, pending_delivery, cancel_intent);
        stored.failed_to_start = failed_to_start;
        stored.awaiting_launch = awaiting_launch && delegate.state == DelegateState::Starting;
        self.write_stored(&path, &stored)
    }

    /// Consume the pre-execution marker atomically before handing the prompt to
    /// any runner. A crash after this write can never prove rejection.
    pub(crate) fn record_launch_intent(&self, id: &str) -> Result<(), StoreError> {
        let _guard = self.thread_lock()?;
        let path = self.delegate_path(id)?;
        let stored = self.read_delegate_file(id, &path)?;
        if !stored.awaiting_launch || stored.delegate.state != DelegateState::Starting
            || stored.cancel_intent.is_some()
        {
            return Err(StoreError::HistoryChanged);
        }
        self.write_stored(&path, &StoredDelegate::from_run(&stored.delegate, false, None))
    }

    /// Read both values from the same atomic record, including after recovery.
    pub(crate) fn delegate_launch_status(&self, id: &str) -> Result<(DelegateRun, bool), StoreError> {
        let stored = self.read_delegate_file(id, &self.delegate_path(id)?)?;
        Ok((stored.delegate, stored.failed_to_start))
    }

    pub(crate) fn fail_delegate_start(
        &self, id: &str, reason: &str, now: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        let _guard = self.thread_lock()?;
        let mut run = self.get_delegate(id)?;
        if run.state != DelegateState::Starting || self.cancel_if_requested(&mut run, now)? {
            return Ok(());
        }
        self.fail_start_locked(&mut run, reason, now)
    }

    /// Only explicit launch rejection and ownerless startup recovery use this path.
    /// A runner can report a terminal result before its start call returns.
    pub(super) fn fail_start_locked(
        &self, run: &mut DelegateRun, reason: &str, now: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        run.state = DelegateState::Failed;
        run.summary = Some(reason.to_owned());
        run.updated_at = now.to_rfc3339();
        let mut stored = StoredDelegate::from_run(run, true, None);
        stored.failed_to_start = true;
        self.write_stored(&self.delegate_path(&run.id)?, &stored)?;
        self.archive_task(&run.id);
        Ok(())
    }

    pub(super) fn read_delegate_file(
        &self,
        expected_id: &str,
        path: &Path,
    ) -> Result<LoadedDelegate, StoreError> {
        let bytes = Self::delegate_bytes(expected_id, path)?;
        Self::parse_delegate(expected_id, &bytes)
    }

    pub(super) fn delegate_bytes(id: &str, path: &Path) -> Result<Vec<u8>, StoreError> {
        read(path, MAX_DELEGATE_FILE_BYTES).map_err(|e| delegate_error(id, e))
    }

    pub(crate) fn delegate_record_active(expected_id: &str, bytes: &[u8]) -> bool {
        Self::parse_delegate(expected_id, bytes)
            .map_or(true, |loaded| !loaded.delegate.state.is_terminal())
    }

    pub(super) fn parse_delegate(expected_id: &str, bytes: &[u8]) -> Result<LoadedDelegate, StoreError> {
        let stored: StoredDelegate = parse_strict_record(bytes, MAX_DELEGATE_FILE_BYTES)?;
        if stored.schema_version != STORE_SCHEMA_VERSION {
            return Err(StoreError::Corrupt(format!(
                "unsupported delegate schema_version {}",
                stored.schema_version
            )));
        }
        let loaded = stored.into_loaded()?;
        let delegate = &loaded.delegate;
        if loaded.failed_to_start && delegate.state != DelegateState::Failed {
            return Err(StoreError::Corrupt("invalid startup failure state".into()));
        }
        if loaded.pending_delivery && !delegate.state.is_terminal() {
            return Err(StoreError::Corrupt(
                "invalid delegate delivery state".into(),
            ));
        }
        validate_id(&delegate.id).map_err(|e| StoreError::Corrupt(e.to_string()))?;
        if delegate.id != expected_id {
            return Err(StoreError::Corrupt(
                "delegate id does not match filename".into(),
            ));
        }
        validate_id(&delegate.parent_thread_id).map_err(|e| StoreError::Corrupt(e.to_string()))?;
        if let Some(start) = &delegate.started_at {
            validate_timestamp(start)?;
        }
        validate_timestamp(&delegate.updated_at)?;
        if let Some(intent) = &loaded.cancel_intent {
            validate_timestamp(&intent.cancel_requested_at)?;
            if intent.reason.len() > MAX_SUMMARY_BYTES {
                return Err(StoreError::Corrupt("cancel reason exceeds maximum size".into()));
            }
        }
        super::delegate_lineage::validate_stored(delegate)?;
        Ok(loaded)
    }

    pub(crate) fn delivery_pending(&self, id: &str) -> Result<bool, StoreError> {
        Ok(self
            .read_delegate_file(id, &self.delegate_path(id)?)?
            .pending_delivery)
    }

    pub(crate) fn acknowledge_delivery(&self, run: &DelegateRun) -> Result<(), StoreError> {
        let _guard = self.thread_lock()?;
        if !run.state.is_terminal() || self.get_delegate(&run.id)? != *run {
            return Err(StoreError::HistoryChanged);
        }
        self.write_delegate(run, false)
    }

    /// Create and atomically persist a new delegate run in [`DelegateState::Starting`].
    /// Verifies that `parent_thread_id` exists in this store.
    pub fn create_delegate(
        &self,
        input: NewDelegate,
        now: DateTime<Utc>,
    ) -> Result<DelegateRun, StoreError> {
        self.create_delegate_with_lineage(input, None, now)
    }

    /// Like [`Self::create_delegate`], writing verified `lineage` in the same
    /// first write. `None` keeps the default worker lineage at depth 1.
    pub fn create_delegate_with_lineage(
        &self,
        input: NewDelegate,
        lineage: Option<DelegateLineage>,
        now: DateTime<Utc>,
    ) -> Result<DelegateRun, StoreError> {
        self.create_delegate_checked(input, lineage, now, |_| Ok(()))
    }

    /// Serialize admission and the Starting write across all daemons sharing this store.
    pub(crate) fn create_delegate_checked<E: From<StoreError>>(
        &self,
        input: NewDelegate,
        lineage: Option<DelegateLineage>,
        now: DateTime<Utc>,
        admit: impl FnOnce(&str) -> Result<(), E>,
    ) -> Result<DelegateRun, E> {
        let _guard = self.thread_lock()?;
        admit(&input.provider)?;
        Ok(self.create_delegate_locked(input, lineage, now)?)
    }

    fn create_delegate_locked(
        &self,
        input: NewDelegate,
        lineage: Option<DelegateLineage>,
        now: DateTime<Utc>,
    ) -> Result<DelegateRun, StoreError> {
        let parent_path = self.thread_path(&input.parent_thread_id)?;
        let parent = self.load_thread(&input.parent_thread_id, &parent_path)?;
        if let Some(ids) = self
            .project_assignment(parent.project_id.as_deref())
            .map_err(|code| StoreError::InvalidInput(code.into()))?
            && !ids.is_empty()
            && !ids.contains(
                &super::project_assignment::canonical(&input.provider)
                    .map_err(|code| StoreError::InvalidInput(code.into()))?,
            )
        {
            return Err(StoreError::InvalidInput(
                "project_provider_not_assigned".into(),
            ));
        }
        let id = match input.id {
            Some(id) => {
                validate_id(&id)?;
                id
            }
            None => generate_id("del")?,
        };
        let path = self.delegate_path(&id)?;
        if crate::storage::regular_exists_no_follow(&path)? {
            return Err(StoreError::AlreadyExists(format!("delegate {id}")));
        }
        let provider = match input.provider.as_str() {
            "qwen4" | "colab" => input.provider,
            id if input.worktree.is_none()
                && lineage.as_ref().is_some_and(|l| l.capability_grant == CapabilityGrant::NONE)
                && crate::provider_ingest::validate_custom_provider_id(id).is_ok()
                && id != "auto" => input.provider,
            _ => validate_provider_name(&input.provider)?,
        };
        validate_model(&input.model)?;
        let worktree = validate_worktree(input.worktree)?;
        let mut record = DelegateRun {
            id,
            parent_thread_id: input.parent_thread_id,
            provider,
            model: input.model,
            worktree,
            state: DelegateState::Starting,
            restart_continuation: None,
            summary: None,
            started_at: Some(now.to_rfc3339()),
            updated_at: now.to_rfc3339(),
            execution_role: ExecutionRole::Worker,
            seat_id: None,
            root_task_id: None,
            parent_run_id: None,
            delegation_depth: MAX_DELEGATION_DEPTH,
            capability_grant: CapabilityGrant::WORKER_DEFAULT,
            task_packet: None,
            prompt_fingerprint: None,
            result_receipt: None,
            checkpoint: None,
        };
        if let Some(lineage) = lineage {
            super::delegate_lineage::apply_lineage(&mut record, lineage)?;
        }
        let mut stored = StoredDelegate::from_run(&record, false, None);
        stored.awaiting_launch = true;
        self.write_stored(&path, &stored)?;
        Ok(record)
    }

    /// Fetch one persisted delegate run by ID. Fails closed on malformed JSON or unsafe IDs.
    pub fn get_delegate(&self, id: &str) -> Result<DelegateRun, StoreError> {
        let path = self.delegate_path(id)?;
        Ok(self.read_delegate_file(id, &path)?.delegate)
    }

    /// List all persisted delegate runs, sorted newest-updated first.
    pub fn list_delegates(&self) -> Result<Vec<DelegateRun>, StoreError> {
        self.latest_delegates(usize::MAX)
    }

    pub(crate) fn latest_delegates(&self, limit: usize) -> Result<Vec<DelegateRun>, StoreError> {
        self.latest_matching_delegates(limit, |_| true)
    }

    pub(crate) fn latest_peer_delegates(
        &self,
        limit: usize,
        owner: &str,
    ) -> Result<Vec<DelegateRun>, StoreError> {
        self.latest_matching_delegates(limit, |run| crate::workload_balancer::linked::owned(owner, run))
    }

    fn latest_matching_delegates(
        &self,
        limit: usize,
        matches: impl Fn(&DelegateRun) -> bool,
    ) -> Result<Vec<DelegateRun>, StoreError> {
        let mut runs = std::collections::BTreeMap::new();
        // Keep full recovery scans independent of the polling cache. Always open
        // safely, including on hits, so permission and redirect errors propagate.
        // Snapshot before I/O so concurrent polls never queue behind a cold scan.
        let cache = self.delegate_cache.snapshot();
        let mut next = Listing::default();
        let mut bytes = 0;
        self.visit_delegate_files(
            || true,
            |id, path| {
                let raw = Self::delegate_bytes(id, path)?;
                // A peer can replace a file without changing its length or timestamp.
                let digest = (limit != usize::MAX).then(|| blake3::hash(&raw));
                let cached = cache.entries.get(id).filter(|(hash, _)| Some(*hash) == digest);
                let run = if let Some((_, run)) = cached {
                    #[cfg(test)]
                    {
                        next.hits += 1;
                    }
                    Arc::clone(run)
                } else {
                    Arc::new(Self::parse_delegate(id, &raw)?.delegate)
                };
                if let Some(hash) = digest
                    && next.entries.len() < MAX_CACHED_RUNS
                    && bytes + raw.len() <= MAX_CACHED_BYTES
                {
                    bytes += raw.len();
                    next.entries.insert(id.to_owned(), (hash, Arc::clone(&run)));
                }
                if !matches(&run) {
                    return Ok(true);
                }
                runs.insert(
                    (std::cmp::Reverse(run.updated_at.clone()), run.id.clone()),
                    run,
                );
                if runs.len() > limit {
                    runs.pop_last();
                }
                Ok(true)
            },
        )?;
        if limit != usize::MAX {
            self.delegate_cache.swap(next);
        }
        Ok(runs.into_values().map(Arc::unwrap_or_clone).collect())
    }

    /// Delegate history identifies its parent by ID alone, even after deletion.
    /// Call under the thread lock before assigning a deterministic or supplied ID.
    pub(super) fn ensure_no_delegate_history(&self, id: &str) -> Result<(), StoreError> {
        if !self.all_delegates(|| true, |run| run.parent_thread_id != id)? {
            return Err(StoreError::AlreadyExists(format!(
                "retained delegate history for thread {id} prevents ID reuse"
            )));
        }
        Ok(())
    }

    /// Stream records without sorting. An incomplete scan never authorizes cleanup.
    pub(crate) fn all_delegates(
        &self,
        within_budget: impl FnMut() -> bool,
        mut accept: impl FnMut(DelegateRun) -> bool,
    ) -> Result<bool, StoreError> {
        self.scan_delegates(within_budget, |row| accept(row.delegate))
    }

    pub(crate) fn pending_completions(
        &self,
        mut deliver: impl FnMut(DelegateRun),
    ) -> Result<(), StoreError> {
        self.scan_delegates(
            || true,
            |row| {
                if row.pending_delivery {
                    deliver(row.delegate);
                }
                true
            },
        )?;
        Ok(())
    }

    fn scan_delegates(
        &self,
        within_budget: impl FnMut() -> bool,
        mut accept: impl FnMut(LoadedDelegate) -> bool,
    ) -> Result<bool, StoreError> {
        self.visit_delegate_files(within_budget, |id, path| {
            Ok(accept(self.read_delegate_file(id, path)?))
        })
    }

    fn visit_delegate_files(
        &self,
        mut within_budget: impl FnMut() -> bool,
        mut accept: impl FnMut(&str, &Path) -> Result<bool, StoreError>,
    ) -> Result<bool, StoreError> {
        verify_dir_no_reparse(&self.delegates_dir)?;
        for entry in fs::read_dir(&self.delegates_dir)? {
            if !within_budget() {
                return Ok(false);
            }
            let entry = entry?;
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                return Err(StoreError::Corrupt("non-UTF-8 delegate filename".into()));
            };
            if name.starts_with(".fw-") && name.ends_with(".tmp") {
                continue;
            }
            let Some(stem) = name.strip_suffix(".json") else {
                continue;
            };
            validate_id(stem).map_err(|e| StoreError::Corrupt(e.to_string()))?;
            if !accept(stem, &path)? {
                return Ok(false);
            }
        }
        Ok(within_budget())
    }

    /// Transition an existing delegate run to a new [`DelegateState`] and persist atomically.
    pub fn transition_delegate(
        &self,
        id: &str,
        next: DelegateState,
        summary: Option<String>,
        now: DateTime<Utc>,
    ) -> Result<DelegateRun, StoreError> {
        self.transition_with_checkpoint(id, next, summary, None, now)
    }

    /// Like [`Self::transition_delegate`], storing the checkpoint state in the same write.
    /// `None` keeps what the run already has.
    pub(crate) fn transition_with_checkpoint(
        &self,
        id: &str,
        next: DelegateState,
        summary: Option<String>,
        checkpoint: Option<fw_contract::work::DelegateCheckpoint>,
        now: DateTime<Utc>,
    ) -> Result<DelegateRun, StoreError> {
        let _guard = self.thread_lock()?;
        self.transition_locked(id, next, summary, checkpoint, now)
    }

    /// [`Self::transition_with_checkpoint`] for a caller that already holds `thread_lock`.
    pub(super) fn transition_locked(
        &self,
        id: &str,
        next: DelegateState,
        summary: Option<String>,
        checkpoint: Option<fw_contract::work::DelegateCheckpoint>,
        now: DateTime<Utc>,
    ) -> Result<DelegateRun, StoreError> {
        if let Some(ref s) = summary
            && s.len() > MAX_SUMMARY_BYTES
        {
            return Err(StoreError::InvalidInput(
                "summary exceeds maximum size".into(),
            ));
        }
        let mut run = self.get_delegate(id)?;
        if !run.state.can_transition_to(next) {
            return Err(StoreError::InvalidTransition {
                from: run.state,
                to: next,
            });
        }
        run.state = next;
        if summary.is_some() {
            run.summary = summary;
        }
        if checkpoint.is_some() {
            run.checkpoint = checkpoint;
            super::delegate_lineage::validate_stored(&run)
                .map_err(|e| StoreError::InvalidInput(e.to_string()))?;
        }
        run.updated_at = now.to_rfc3339();
        self.write_delegate(&run, next.is_terminal())?;
        if next.is_terminal() {
            self.archive_task(id);
        }
        Ok(run)
    }

    fn archive_task(&self, id: &str) {
        if crate::project_memory::Store::new(self.state_dir()).archive_task(id).is_err() {
            eprintln!("task archive unavailable");
        }
    }
}
