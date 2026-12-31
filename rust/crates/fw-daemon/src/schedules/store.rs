//! Schedule persistence, atomic mutations and record management.

use super::monitor::StoredMonitor;
use super::validation::{
    apply_routing, explicit_target, schedule_target, validate_core_id, validate_display_timezone,
    validate_optional_id, validate_prompt, validate_requested_status,
};
use super::*;
#[cfg(test)]
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::{
    collections::{BTreeMap, BTreeSet}, path::{Path, PathBuf}, sync::{Mutex, MutexGuard}, time::Duration,
};

mod claims;
mod runs;
pub(crate) use claims::{
    RecoveredOrphan, live_schedule_claims, refirable_occurrence_roots, schedule_delegate_root,
};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct PersistedSchedules {
    pub(super) version: u32,
    #[serde(default)] pub(super) max_fence_epoch: u64,
    #[serde(deserialize_with = "schedule_output::read_items")] pub(super) items: Vec<ScheduleRecord>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")] pub(super) orphan_retries: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")] pub(super) staged_outputs: BTreeSet<String>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct ScheduleSnapshot {
    pub(super) max_fence_epoch: u64,
    pub(super) records: BTreeMap<String, ScheduleRecord>,
    // Delegate root -> remaining thread targets. An empty list still needs a delegate scan.
    orphan_retries: BTreeMap<String, Vec<String>>,
    pub(super) staged_outputs: BTreeSet<String>,
}

fn generate_schedule_id(
    existing: &BTreeMap<String, ScheduleRecord>,
) -> Result<String, ScheduleError> {
    for _ in 0..16 {
        let mut bytes = [0u8; 8];
        getrandom::fill(&mut bytes)
            .map_err(|_| ScheduleError::Io("schedule ID entropy failed".into()))?;
        let id = format!("sched-{}", hex::encode(bytes));
        if !existing.contains_key(&id) {
            return Ok(id);
        }
    }
    Err(ScheduleError::Io("unable to allocate unique schedule ID".into()))
}

#[derive(Debug)]
pub struct ScheduleStore {
    fleet_epoch: Mutex<Option<u64>>,
    pub(super) path: Option<PathBuf>,
    items: Mutex<ScheduleSnapshot>,
    // Guarded in items -> revision order. Never use metadata as evidence of equality.
    revision: Mutex<Option<blake3::Hash>>,
    #[cfg(test)]
    parses: AtomicUsize,
    due_hint: crate::due_hint::DueHint,
    claim_logs: claims::ClaimLogs,
    pub(super) memory_state: state_db::MemoryState,
    needs_output_recovery: std::sync::atomic::AtomicBool,
    #[cfg(test)] pub(super) fail_persist: AtomicBool,
    #[cfg(test)] pub(super) fail_persist_remaining: AtomicUsize,
    #[cfg(test)] pub(super) persist_count: AtomicUsize,
    #[cfg(test)] pub(super) scan_count: AtomicUsize,
}

impl ScheduleStore {
    /// The directory of a durable store, for files that live beside it.
    pub(crate) fn state_dir(&self) -> Option<&Path> {
        let parent = self.path.as_deref()?.parent().unwrap_or(Path::new("."));
        Some(if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        })
    }

    pub fn in_memory() -> Self {
        Self {
            path: None,
            fleet_epoch: Mutex::default(),
            revision: Mutex::default(),
            memory_state: Default::default(),
            #[cfg(test)]
            parses: AtomicUsize::new(0),
            items: Mutex::default(),
            due_hint: crate::due_hint::DueHint::new(),
            claim_logs: Default::default(),
            needs_output_recovery: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)] fail_persist: AtomicBool::new(false),
            #[cfg(test)] fail_persist_remaining: AtomicUsize::new(0),
            #[cfg(test)] persist_count: AtomicUsize::new(0),
            #[cfg(test)] scan_count: AtomicUsize::new(0),
        }
    }
    pub(super) fn mark_output_recovery(&self) {
        self.needs_output_recovery.store(true, std::sync::atomic::Ordering::Release);
    }
    pub(super) fn take_output_recovery(&self) -> bool {
        self.needs_output_recovery.swap(false, std::sync::atomic::Ordering::AcqRel)
    }
    pub fn open(path: impl AsRef<Path>) -> Result<Self, ScheduleError> { Self::open_at(path.as_ref(), None) }
    /// Bind this writer to a fleet lease. Cadence runs use fleet_once IDs.
    pub fn open_fleet_once(path: impl AsRef<Path>, epoch: u64) -> Result<Self, ScheduleError> { Self::open_at(path.as_ref(), Some(epoch)) }

    fn open_at(path: &Path, fleet_epoch: Option<u64>) -> Result<Self, ScheduleError> {
        let store = Self {
            path: Some(path.to_owned()),
            fleet_epoch: Mutex::new(fleet_epoch),
            ..Self::in_memory()
        };
        let current = store.snapshot(true)?.max_fence_epoch;
        // Leftover rows are only clutter. A database that cannot be read, or a
        // writer that holds the lock, must not stop schedules that need neither.
        if current == fleet_epoch.unwrap_or_default()
            && let Err(err) = store.prune_orphan_state()
        {
            eprintln!("warning: stale schedule notes and monitor rows were not removed: {err}");
        }
        Ok(store)
    }

    pub(super) fn fleet_epoch(&self) -> Option<u64> {
        *self.fleet_epoch.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Keep one epoch across the writer check, occurrence IDs and durable commit.
    pub fn set_fleet_epoch(&self, epoch: u64) {
        let _items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        let mut current = self.fleet_epoch.lock().unwrap_or_else(|e| e.into_inner());
        *current = Some(epoch.max(current.unwrap_or_default()));
    }

    fn read_records(path: &Path) -> Result<ScheduleSnapshot, ScheduleError> {
        let mut snapshot = ScheduleSnapshot::default();
        Self::in_memory().refresh_records(path, &mut snapshot)?;
        Ok(snapshot)
    }

    fn refresh_records(
        &self,
        path: &Path,
        current: &mut ScheduleSnapshot,
    ) -> Result<(), ScheduleError> {
        let mut revision = self.revision.lock().unwrap_or_else(|e| e.into_inner());
        let mut snapshot = ScheduleSnapshot::default();
        let mut digest = None;
        if crate::storage::regular_exists_no_follow(path)? {
            let bytes = crate::storage::read(path, MAX_SCHEDULES_FILE_BYTES)?;
            digest = Some(blake3::hash(&bytes));
            if *revision == digest {
                return Ok(());
            }
            #[cfg(test)]
            self.parses.fetch_add(1, Ordering::Relaxed);
            let raw = String::from_utf8(bytes)
                .map_err(|e| ScheduleError::Io(format!("corrupt schedules file: {e}")))?;
            let parsed: PersistedSchedules = serde_json::from_str(&raw)
                .map_err(|e| ScheduleError::Io(format!("corrupt schedules file: {e}")))?;
            if parsed.version != SCHEDULES_FILE_VERSION {
                return Err(ScheduleError::Io(format!(
                    "unsupported schedules file version: {}",
                    parsed.version
                )));
            }
            if parsed.items.len() > MAX_SCHEDULES {
                return Err(ScheduleError::CapacityExceeded);
            }
            for (root, targets) in &parsed.orphan_retries {
                if !claims::valid_targets(root, targets) {
                    return Err(ScheduleError::Io("invalid schedule recovery targets".into()));
                }
            }
            snapshot.max_fence_epoch = parsed.max_fence_epoch;
            snapshot.orphan_retries = parsed.orphan_retries;
            snapshot.staged_outputs = parsed.staged_outputs;
            let map = &mut snapshot.records;
            for mut item in parsed.items {
                if item.category == ScheduleCategory::ModelCalibration {
                    item.execution_mode = ExecutionMode::Direct;
                }
                // A hand-edited route that writes would reject never fires.
                if let Some(why) = item.routing_violation()
                    && item.status == ScheduleStatus::Active
                {
                    item.status = ScheduleStatus::Paused;
                    item.next_run_at_ms = None;
                    item.retry = None;
                    item.last_outcome = Some(format_error_outcome(&ScheduleError::invalid_input(
                        format!("invalid_routing: {why}"),
                    )));
                }
                let target = item.target_thread_id.as_deref().unwrap_or_default();
                if item.route == RunRoute::Thread
                    && ((item.execution_mode != ExecutionMode::Direct && target.is_empty())
                        || (item.legacy_target && crate::threads::validate_id(target).is_err()))
                {
                    item.target_thread_id = Some(crate::threads::MAIN_CONSOLE_THREAD_ID.into());
                }
                if item.id.trim().is_empty() {
                    return Err(ScheduleError::Io("schedule record missing id".into()));
                }
                if map.contains_key(&item.id) {
                    return Err(ScheduleError::Io(format!(
                        "duplicate schedule id in store: {}",
                        item.id
                    )));
                }
                if item.run_history.len() > MAX_RUN_HISTORY {
                    return Err(ScheduleError::Io(format!(
                        "run history exceeds {MAX_RUN_HISTORY} entries for schedule: {}",
                        item.id
                    )));
                }
                map.insert(item.id.clone(), item);
            }
        }
        *current = snapshot;
        *revision = digest;
        if digest.is_some() {
            self.mark_output_recovery();
        }
        Ok(())
    }

    pub(super) fn snapshot(
        &self,
        require_fresh: bool,
    ) -> Result<MutexGuard<'_, ScheduleSnapshot>, ScheduleError> {
        let mut map = self
            .items
            .lock()
            .map_err(|_| ScheduleError::Io("schedule lock poisoned".into()))?;
        // Atomic replacement gives readers a complete document even during edits.
        if let Some(path) = &self.path {
            match self.refresh_records(path, &mut map) {
                Ok(()) => {}
                Err(err) if require_fresh => return Err(err),
                // Preserve the last committed view on a failed read. Never write or
                // schedule from that fallback.
                Err(_) => {}
            }
        }
        Ok(map)
    }

    fn persist_locked(&self, snapshot: &ScheduleSnapshot) -> Result<(), ScheduleError> {
        #[cfg(test)]
        {
            let mut inject = self.fail_persist.load(Ordering::SeqCst);
            if !inject {
                let mut rem = self.fail_persist_remaining.load(Ordering::SeqCst);
                while rem > 0 {
                    match self.fail_persist_remaining.compare_exchange_weak(
                        rem,
                        rem - 1,
                        Ordering::SeqCst,
                        Ordering::SeqCst,
                    ) {
                        Ok(_) => {
                            inject = true;
                            break;
                        }
                        Err(actual) => rem = actual,
                    }
                }
            }
            if inject {
                return Err(ScheduleError::Io("injected persist failure".into()));
            }
        }
        #[cfg(test)]
        self.persist_count.fetch_add(1, Ordering::SeqCst);
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            crate::storage::ensure_dir_no_reparse(parent)?;
        }
        #[derive(Serialize)]
        struct BorrowedSchedules<'a> {
            version: u32,
            max_fence_epoch: u64,
            items: Vec<&'a ScheduleRecord>,
            #[serde(skip_serializing_if = "BTreeMap::is_empty")]
            orphan_retries: &'a BTreeMap<String, Vec<String>>,
            #[serde(skip_serializing_if = "BTreeSet::is_empty")]
            staged_outputs: &'a BTreeSet<String>,
        }
        let payload = BorrowedSchedules {
            version: SCHEDULES_FILE_VERSION,
            max_fence_epoch: snapshot.max_fence_epoch,
            items: snapshot.records.values().collect(),
            orphan_retries: &snapshot.orphan_retries,
            staged_outputs: &snapshot.staged_outputs,
        };
        let bytes = serde_json::to_vec_pretty(&payload)
            .map_err(|e| ScheduleError::Io(format!("serialize failed: {e}")))?;
        if bytes.len() > MAX_SCHEDULES_FILE_BYTES {
            return Err(ScheduleError::CapacityExceeded);
        }
        crate::storage::atomic(path, &bytes, None)?;
        Ok(())
    }

    fn write_claim_metadata(marker: &Path, run: &DueScheduleRun) -> Result<(), ScheduleError> {
        let bytes = claims::encode_claim(run)?;
        crate::storage::atomic(&marker.with_extension("claim"), &bytes, None)?;
        Ok(())
    }

    /// Stage mutations on a cloned snapshot, persist atomically to disk, and
    /// commit to in-memory state only after persistence succeeds.
    pub(super) fn mutate_and_persist<T>(
        &self,
        f: impl FnOnce(&mut BTreeMap<String, ScheduleRecord>) -> Result<(bool, T), ScheduleError>,
    ) -> Result<T, ScheduleError> {
        self.mutate_snapshot(|snapshot| f(&mut snapshot.records))
    }

    pub(super) fn mutate_snapshot<T>(
        &self,
        f: impl FnOnce(&mut ScheduleSnapshot) -> Result<(bool, T), ScheduleError>,
    ) -> Result<T, ScheduleError> {
        // Serialize the entire read/modify/replace across primary and staging.
        let _writer = if let Some(path) = &self.path {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                crate::storage::ensure_dir_no_reparse(parent)?;
            }
            Some(fw_core::storage::lock_sidecar(
                &path.with_extension("json.lock"),
                Duration::from_secs(2),
                Duration::from_millis(10),
            )?)
        } else {
            None
        };
        let mut map = self.snapshot(true)?;
        self.check_writer(map.max_fence_epoch)?;
        let mut staged = map.clone();
        staged.max_fence_epoch = self.fleet_epoch().unwrap_or_default();
        let (changed, result) = f(&mut staged)?;
        if changed {
            Self::prune_staged_outputs(&mut staged);
            self.cascade_state(&map.records, &staged.records, || self.persist_locked(&staged))?;
            // The next read must apply the same load-time normalization as a restart.
            *self.revision.lock().unwrap_or_else(|e| e.into_inner()) = None;
            self.prune_outputs(&map.records, &staged.records);
            *map = staged;
            self.due_hint.invalidate();
        }
        Ok(result)
    }

    pub fn create(
        &self,
        req: CreateScheduleRequest,
        now_ms: i64,
    ) -> Result<ScheduleRecord, ScheduleError> {
        self.create_reserved(req, now_ms, None, false)
    }

    pub(crate) fn submit(
        &self,
        body: CreateScheduleBody,
        now_ms: i64,
    ) -> Result<ScheduleRecord, ScheduleError> {
        use crate::execution_journal::{Admission, Ticket};
        if body.auto_retire && (body.schedule.status != Some(ScheduleStatus::Paused)
            || body.schedule.max_iterations != Some(1))
        {
            return Err(ScheduleError::InvalidInput(
                "auto_retire requires a paused single-run schedule".into(),
            ));
        }
        let Some(key) = body.client_request_id else {
            return self.create_reserved(body.schedule, now_ms, None, body.auto_retire);
        };
        let dir = self
            .state_dir()
            .ok_or_else(|| ScheduleError::Io("durable schedule store required".into()))?;
        // Serialize keyed creates through publication, so simultaneous retries
        // see the committed record, never a transient missing schedule.
        crate::storage::ensure_dir_no_reparse(dir)?;
        let _submit = fw_core::storage::lock_sidecar(
            &dir.join("schedule-submit.lock"),
            fw_core::storage::LOCK_WAIT,
            crate::execution_journal::POLL,
        )?;
        let id = generate_schedule_id(&BTreeMap::new())?;
        let target = schedule_target(&body.schedule)?;
        let scope = format!("schedule/{}", target.as_deref().unwrap_or_default());
        self.check_writer(self.snapshot(true)?.max_fence_epoch)?;
        let admission = if body.auto_retire {
            Ticket::begin_submitted(dir, &scope, &key, &(&body.schedule, true), &id, None)?
        } else {
            Ticket::begin_submitted(dir, &scope, &key, &body.schedule, &id, None)?
        };
        match admission {
            Admission::New(ticket) => {
                let result = self.create_reserved(body.schedule, now_ms, Some(id), body.auto_retire);
                match &result {
                    Ok(_) => ticket.confirm(201)?,
                    Err(ScheduleError::Io(_)) => ticket.unknown()?,
                    Err(_) => ticket.release()?,
                }
                result
            }
            Admission::Replay(r) => self
                .snapshot(true)?
                .records
                .get(&r.root)
                .filter(|record| record.target_thread_id == target)
                .cloned()
                .ok_or(ScheduleError::RequestConflict),
            Admission::Busy => Err(ScheduleError::Backlogged),
            Admission::Conflict => Err(ScheduleError::RequestConflict),
        }
    }

    fn create_reserved(
        &self,
        req: CreateScheduleRequest,
        now_ms: i64,
        reserved: Option<String>,
        auto_retire: bool,
    ) -> Result<ScheduleRecord, ScheduleError> {
        validate_core_id(req.core_id.as_deref())?;
        let name = validate_short_label(&req.name, "name", MAX_NAME_LEN)?;
        let prompt = validate_prompt(&req.prompt)?;
        let target_thread_id = schedule_target(&req)?;
        let status = req.status.unwrap_or(ScheduleStatus::Active);
        validate_requested_status(&status)?;
        let category = req.category.unwrap_or_default();
        let timezone = validate_display_timezone(req.timezone.as_deref())?;
        if let Some(0) = req.max_iterations {
            return Err(ScheduleError::InvalidInput(
                "max_iterations must be >= 1 when set".into(),
            ));
        }
        let target_given = explicit_target(req.target_thread_id.as_deref());
        let provider = validate_optional_id(req.provider, "provider")?;
        let model = validate_optional_id(req.model, "model")?;
        let reasoning_effort = validate_reasoning_effort(req.reasoning_effort)?;
        let next_run_at_ms = compute_next_run_ms(&req.cadence, now_ms)?;
        let monitor = req.monitor.map(StoredMonitor::accept).transpose()?;

        self.mutate_and_persist(|staged| {
            staged.retain(|_, record| !record.retired(now_ms));
            if staged.len() >= MAX_SCHEDULES {
                return Err(ScheduleError::CapacityExceeded);
            }
            let id = match reserved {
                Some(id) if staged.contains_key(&id) => return Err(ScheduleError::RequestConflict),
                Some(id) => id,
                None => generate_schedule_id(staged)?,
            };
            let mut record = ScheduleRecord {
                read_only: req.read_only,
                target_node: req.target_node,
                auto_retire,
                stall: None,
                monitor,
                retry: None,
                free_runs: 0,
                compute: req.compute,
                route: req.route,
                actions_mode: req.actions_mode,
                backlog_repo: None,
                core_id: req.core_id,
                id: id.clone(),
                name,
                prompt,
                cadence: req.cadence,
                status,
                category,
                legacy_target: false,
                execution_mode: if category == ScheduleCategory::ModelCalibration {
                    ExecutionMode::Direct
                } else {
                    req.execution_mode
                },
                use_schedule_provider: req.use_schedule_provider,
                target_thread_id,
                provider,
                model,
                reasoning_effort,
                max_iterations: req.max_iterations,
                timezone,
                run_count: 0,
                created_at_ms: now_ms,
                next_run_at_ms: Some(next_run_at_ms),
                last_run_at_ms: None,
                last_outcome: None,
                run_history: Vec::new(),
            };
            apply_routing(&mut record, None, req.backlog_repo, target_given)?;
            record.validate_provider()?;
            staged.insert(id, record.clone());
            Ok((true, record))
        })
    }

    pub fn list(&self) -> Result<Vec<ScheduleRecord>, ScheduleError> {
        self.list_filtered(None)
    }

    pub fn list_filtered(
        &self,
        category: Option<ScheduleCategory>,
    ) -> Result<Vec<ScheduleRecord>, ScheduleError> {
        let map = self.snapshot(false)?;
        Ok(map.records
            .values()
            .filter(|r| category.is_none_or(|c| r.category == c))
            .cloned()
            .collect())
    }

    pub fn get(&self, id: &str) -> Result<Option<ScheduleRecord>, ScheduleError> {
        let map = self.snapshot(false)?;
        Ok(map.records.get(id).cloned())
    }

    pub fn pause(&self, id: &str) -> Result<ScheduleRecord, ScheduleError> {
        self.mutate_and_persist(|staged| {
            let record = staged
                .get_mut(id)
                .ok_or_else(|| ScheduleError::NotFound(id.to_owned()))?;
            let changed = if record.status == ScheduleStatus::Active {
                record.status = ScheduleStatus::Paused;
                record.retry = None;
                true
            } else if record.status == ScheduleStatus::Paused && record.retry.is_some() {
                record.retry = None;
                true
            } else {
                false
            };
            Ok((changed, record.clone()))
        })
    }

    pub fn resume(&self, id: &str, now_ms: i64) -> Result<ScheduleRecord, ScheduleError> {
        self.mutate_and_persist(|staged| {
            let record = staged
                .get_mut(id)
                .ok_or_else(|| ScheduleError::NotFound(id.to_owned()))?;
            let changed = if record.status == ScheduleStatus::Paused {
                record.auto_retire = false;
                record.retry = None;
                record.next_run_at_ms = Some(compute_next_run_ms(&record.cadence, now_ms)?);
                record.status = ScheduleStatus::Active;
                true
            } else {
                false
            };
            Ok((changed, record.clone()))
        })
    }

    pub(super) fn retire_one_shots(&self, now_ms: i64) -> Result<(), ScheduleError> {
        // Avoid disk reads and writer contention on ordinary idle ticks.
        if !self.items.lock().is_ok_and(|map| map.records.values().any(|r| r.retired(now_ms))) {
            return Ok(());
        }
        self.mutate_and_persist(|records| {
            let before = records.len();
            records.retain(|_, record| !record.retired(now_ms));
            Ok((before != records.len(), ()))
        })
    }

    pub fn delete(&self, id: &str) -> Result<ScheduleRecord, ScheduleError> {
        self.mutate_and_persist(|staged| {
            let removed = staged
                .remove(id)
                .ok_or_else(|| ScheduleError::NotFound(id.to_owned()))?;
            Ok((true, removed))
        })
    }

    /// Edit a schedule in place. A cadence change recomputes `next_run_at_ms`
    /// from `now_ms`, and so does resuming a paused schedule; pausing keeps it.
    /// A completed schedule can be renamed or re-prompted but never restarted.
    pub fn update(
        &self,
        id: &str,
        patch: UpdateScheduleRequest,
        now_ms: i64,
    ) -> Result<ScheduleRecord, ScheduleError> {
        let UpdateScheduleRequest {
            compute,
            monitor,
            read_only, target_node,
            execution_mode,
            route,
            actions_mode,
            backlog_repo,
            use_schedule_provider,
            target_thread_id,
            model,
            core_id,
            name,
            prompt,
            cadence,
            category,
            status,
            provider,
            timezone,
            reasoning_effort,
        } = patch;
        validate_core_id(core_id.as_deref().filter(|v| !v.is_empty()))?;
        let model = model
            .map(|raw| validate_optional_id(Some(raw), "model"))
            .transpose()?;
        let target_given = explicit_target(target_thread_id.as_deref());
        let target = target_thread_id.map(schedule_output::target).transpose()?;
        if compute.is_none()
            && monitor.is_none()
            && route.is_none()
            && actions_mode.is_none()
            && backlog_repo.is_none()
            && core_id.is_none()
            && read_only.is_none() && target_node.is_none()
            && execution_mode.is_none()
            && use_schedule_provider.is_none()
            && target.is_none()
            && model.is_none()
            && name.is_none()
            && prompt.is_none()
            && cadence.is_none()
            && category.is_none()
            && status.is_none()
            && timezone.is_none()
            && provider.is_none()
            && reasoning_effort.is_none()
        {
            return Err(ScheduleError::InvalidInput("no fields to update".into()));
        }
        let monitor = monitor
            .map(|change| change.map(StoredMonitor::accept).transpose())
            .transpose()?;
        let name = name
            .map(|raw| validate_short_label(&raw, "name", MAX_NAME_LEN))
            .transpose()?;
        let prompt = prompt.map(|raw| validate_prompt(&raw)).transpose()?;
        let provider = provider
            .map(|raw| validate_optional_id(Some(raw), "provider"))
            .transpose()?;
        if let Some(status) = &status {
            validate_requested_status(status)?;
        }
        // `Some(None)` clears the stored time zone; `None` leaves it untouched.
        let timezone = timezone
            .map(|raw| validate_display_timezone(Some(&raw)))
            .transpose()?;
        // `Some(None)` clears the stored reasoning effort; `None` leaves it untouched.
        let reasoning_effort = reasoning_effort
            .map(|raw| validate_reasoning_effort(Some(raw)))
            .transpose()?;
        // Validated before the lock so an invalid cadence never reaches the store.
        let cadence_next_ms = cadence
            .as_ref()
            .map(|cadence| compute_next_run_ms(cadence, now_ms))
            .transpose()?;

        self.mutate_and_persist(|staged| {
            let record = staged
                .get_mut(id)
                .ok_or_else(|| ScheduleError::NotFound(id.to_owned()))?;
            let before = record.clone();
            record.auto_retire = false; // An explicit edit adopts the temporary record.
            if let Some(model) = model {
                record.model = model;
            }
            if execution_mode.is_some_and(|mode| mode != record.execution_mode)
                || (target.is_some() && target != record.target_thread_id)
            {
                record.legacy_target = false;
            }
            if let Some(flag) = read_only {
                record.read_only = flag;
            }
            if let Some(node) = target_node {
                record.target_node = node;
            }
            if let Some(mode) = execution_mode {
                record.execution_mode = mode;
            }
            if let Some(pin) = use_schedule_provider {
                record.use_schedule_provider = pin;
            }
            if let Some(id) = target {
                record.target_thread_id = Some(id);
            }
            if record.status == ScheduleStatus::Completed && (status.is_some() || cadence.is_some())
            {
                return Err(ScheduleError::InvalidInput(
                    "a completed schedule cannot change status or cadence".into(),
                ));
            }
            if let Some(id) = core_id {
                record.core_id = (!id.is_empty()).then_some(id);
            }
            if let Some(name) = name {
                record.name = name;
            }
            if let Some(prompt) = prompt {
                record.prompt = prompt;
            }
            if let Some(timezone) = timezone {
                record.timezone = timezone;
            }
            if let Some(compute) = compute {
                record.compute = compute;
                stall::replace(record);
            }
            if let Some(monitor) = monitor {
                record.monitor = monitor;
            }
            if let Some(provider) = provider {
                record.provider = provider;
            }
            if let Some(reasoning_effort) = reasoning_effort {
                record.reasoning_effort = reasoning_effort;
            }
            if let Some(category) = category {
                record.category = category;
            }
            if record.category == ScheduleCategory::ModelCalibration {
                record.execution_mode = ExecutionMode::Direct;
            }
            if let Some(mode) = actions_mode {
                record.actions_mode = mode;
            }
            apply_routing(record, route, backlog_repo, target_given)?;
            record.validate_provider()?;
            let resumed =
                status == Some(ScheduleStatus::Active) && record.status == ScheduleStatus::Paused;
            let paused = status == Some(ScheduleStatus::Paused);
            if let Some(status) = status {
                record.status = status;
            }
            if paused {
                record.retry = None;
            }
            if let Some(cadence) = cadence {
                record.cadence = cadence;
                record.retry = None;
                record.next_run_at_ms = cadence_next_ms;
            } else if resumed {
                record.retry = None;
                record.next_run_at_ms = Some(compute_next_run_ms(&record.cadence, now_ms)?);
            }
            Ok((*record != before, record.clone()))
        })
    }
}

impl ScheduleRecord {
    fn retired(&self, now_ms: i64) -> bool {
        // Leave time to read the terminal receipt and collect registrations
        // abandoned before POST /run. Never expire a pending occurrence.
        const GRACE_MS: i64 = 5 * 60 * 1000;
        if !self.auto_retire || self.max_iterations != Some(1) {
            return false;
        }
        let since = match (self.run_history.as_slice(), &self.status) {
            ([], ScheduleStatus::Paused) if self.run_count == 0 => Some(self.created_at_ms),
            ([run], ScheduleStatus::Completed) if run.status != OccurrenceStatus::Pending => run.finished_at_ms,
            _ => None,
        };
        since.is_some_and(|at| now_ms.saturating_sub(at) >= GRACE_MS)
    }
}

#[test]
fn repeated_reads_reuse_only_validated_bytes() {
    let root = crate::storage::tests::temp_root("schedule-revision");
    let path = root.join("schedules.json");
    let bytes = format!(r#"{{"version":{},"items":[]}}"#, SCHEDULES_FILE_VERSION);
    std::fs::write(&path, &bytes).unwrap();
    let store = ScheduleStore::open(&path).unwrap();
    assert!(store.list().unwrap().is_empty());
    assert_eq!(store.parses.load(Ordering::Relaxed), 1);
    std::fs::write(&path, bytes.replace("items", "other")).unwrap();
    assert!(store.snapshot(true).is_err());
    assert_eq!(store.parses.load(Ordering::Relaxed), 2);
    let _ = std::fs::remove_dir_all(root);
}
