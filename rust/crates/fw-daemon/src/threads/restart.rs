#![forbid(unsafe_code)]

use super::*;
use std::collections::{BTreeMap, BTreeSet};
use crate::restart_continuation::{
    ContinuationPlan, DEFAULT_MAX_CONSECUTIVE_RESTARTS, Decision, FailReason, LiveEvidence,
    ParentLink, RestartInput, RunRecord, RunStatus, StopEvidence, ThreadState, decide,
};

const MAX_RESTART_RECORD_BYTES: usize = 4096;
const DELEGATE_RECOVERY_ROLE: &str = "delegate-recovery";

fn restart_id(prefix: &str, key: &str) -> String {
    let digest = format!("{:x}", Sha256::digest(key.as_bytes()));
    format!("{prefix}{}", &digest[..MAX_ID_LEN - prefix.len()])
}
const RESUME_NOTE: &str =
    "The daemon stopped during the previous turn. Review its progress before continuing.";
const FAILED_NOTE: &str =
    "The daemon stopped during this turn too many times. The interrupted run was marked failed.";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordedRun {
    // Oldest to newest. Keep only the predecessors needed for the crash-loop limit.
    runs: Vec<RunRecord>,
    continuation: Option<ContinuationPlan>,
}

impl ThreadStore {
    fn read_recorded_run(&self, path: &Path) -> Result<Option<RecordedRun>, StoreError> {
        match read(path, MAX_RESTART_RECORD_BYTES) {
            Ok(raw) => {
                let record: RecordedRun = parse_strict_record(&raw, MAX_RESTART_RECORD_BYTES)?;
                if record.runs.is_empty()
                    || record.runs.len() > DEFAULT_MAX_CONSECUTIVE_RESTARTS as usize + 1
                {
                    return Err(StoreError::Corrupt(
                        "invalid restart run history length".into(),
                    ));
                }
                for run in &record.runs {
                    validate_id(&run.id).map_err(|error| StoreError::Corrupt(error.to_string()))?;
                }
                Ok(Some(record))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub(crate) fn begin_recorded_run(
        &self,
        thread_id: &str,
        message_id: String,
        now: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        let _guard = self.thread_lock()?;
        validate_id(thread_id)?;
        validate_id(&message_id)?;
        ensure_dir_no_reparse(&self.restart_runs_dir)?;
        let path = self.restart_runs_dir.join(format!("{thread_id}.json"));
        let (mut runs, predecessor) = self
            .read_recorded_run(&path)?
            .filter(|record| record.continuation.is_some())
            .map_or_else(
                || Ok::<_, StoreError>((Vec::new(), None)),
                |record| {
                    let plan = record.continuation.expect("continuation filtered above");
                    let thread = self.load_thread(thread_id, &self.thread_path(thread_id)?)?;
                    let note_id = restart_id("restart_", &plan.message_id);
                    if thread.messages.iter().any(|message| message.id == note_id) {
                        Ok((record.runs, Some(plan.source_run_id)))
                    } else {
                        Ok((Vec::new(), None))
                    }
                },
            )?;
        if runs.len() > DEFAULT_MAX_CONSECUTIVE_RESTARTS as usize {
            runs.remove(0);
        }
        runs.push(RunRecord {
            id: message_id,
            status: RunStatus::Running,
            requested_at_ms: now.timestamp_millis(),
            completed_at_ms: None,
            restart_continuation_of: predecessor,
            started: true,
            latest_turn: None,
        });
        Self::write_recorded_run(
            &path,
            &RecordedRun {
                runs,
                continuation: None,
            },
        )
    }

    pub(crate) fn finish_recorded_run(
        &self,
        thread_id: &str,
        status: RunStatus,
        now: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        let _guard = self.thread_lock()?;
        validate_id(thread_id)?;
        let path = self.restart_runs_dir.join(format!("{thread_id}.json"));
        if let Some(mut record) = self.read_recorded_run(&path)?
            && let Some(run) = record.runs.last_mut()
            && run.status == RunStatus::Running
        {
            run.status = status;
            run.completed_at_ms = Some(now.timestamp_millis());
            Self::write_recorded_run(&path, &record)?;
        }
        Ok(())
    }

    fn write_recorded_run(path: &Path, record: &RecordedRun) -> Result<(), StoreError> {
        let bytes = serde_json::to_vec(record).map_err(io::Error::other)?;
        atomic(path, &bytes, None)?;
        Ok(())
    }

    /// Reconcile persisted work before serving session requests. Recovery only reads
    /// bounded local records and never starts a provider process.
    pub(crate) fn reconcile_interrupted_runs(&self, now: DateTime<Utc>) -> Result<(), StoreError> {
        let live_refills = crate::backlog::reconcile_refills(self)?;
        let _guard = self.thread_lock()?;
        // Probe live `.started` locks after acquiring `thread_lock` so a concurrent
        // shared-state daemon cannot create a delegate between the claim snapshot and scan.
        let live_schedules = crate::schedules::live_schedule_claims(self.state_dir());
        verify_dir_no_reparse(&self.restart_runs_dir)?;
        match fs::read_dir(&self.restart_runs_dir) {
            Ok(entries) => {
                for entry in entries {
                    let path = entry?.path();
                    let Some(thread_id) = path.file_stem().and_then(|name| name.to_str()) else {
                        continue;
                    };
                    if !path.extension().is_some_and(|ext| ext == "json") {
                        continue;
                    }
                    self.reconcile_or_defer_recorded_run(thread_id, &path, now);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        for mut run in self.list_delegates()? {
            if !run.state.is_terminal()
                && !live_refills.live.contains(&run.id)
                && !live_schedules.is_live_delegate(&run.id)
                && let Err(error) = self.reconcile_delegate(&mut run, now)
            {
                eprintln!("warning: delegate run recovery failed: {error}");
            }
        }
        Ok(())
    }

    // A live owner or a failed probe/write leaves this target for a later pass.
    fn reconcile_or_defer_recorded_run(&self, id: &str, path: &Path, now: DateTime<Utc>) -> bool {
        match self.has_active_thread_prompt_lock(id) {
            Ok(true) => return true,
            Ok(false) => {}
            Err(error) => {
                eprintln!("warning: thread prompt lock probe failed for {id}: {error}");
                return true;
            }
        }
        if let Err(error) = self.reconcile_recorded_run(id, path, now) {
            eprintln!("warning: recorded run recovery failed: {error}");
            return true;
        }
        false
    }

    /// Return only roots that still need work. Strip successful thread targets
    /// before retrying a delegate so a later, unrelated turn is never revisited.
    pub(crate) fn reconcile_orphaned_schedule_runs_in_dir(
        state_dir: &Path,
        orphans: &mut BTreeMap<String, crate::schedules::RecoveredOrphan>,
        now: DateTime<Utc>,
    ) -> Result<BTreeSet<String>, StoreError> {
        let sessions_dir = state_dir.join(super::model::SESSIONS_DIR);
        match fs::symlink_metadata(&sessions_dir) {
            Ok(meta) if !crate::storage::is_reparse_or_symlink(&meta) && meta.is_dir() => {}
            Ok(_) => return Err(StoreError::Io(crate::storage::invalid("invalid sessions dir"))),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
            Err(err) => return Err(err.into()),
        }
        let store = Self::open(state_dir)?;
        store.reconcile_orphaned_schedule_runs(orphans, now)
    }

    fn reconcile_orphaned_schedule_runs(
        &self,
        orphans: &mut BTreeMap<String, crate::schedules::RecoveredOrphan>,
        now: DateTime<Utc>,
    ) -> Result<BTreeSet<String>, StoreError> {
        let _guard = self.thread_lock()?;
        let live_schedules = crate::schedules::live_schedule_claims(self.state_dir());
        verify_dir_no_reparse(&self.restart_runs_dir)?;
        let mut retry = BTreeSet::new();
        let mut deferred = BTreeMap::new();
        orphans.retain(|_, orphan| live_schedules.retain_outstanding(orphan));
        for (root, orphan) in orphans.iter_mut() {
            orphan.thread_ids.retain(|thread_id| {
                *deferred.entry(thread_id.clone()).or_insert_with(|| {
                    if validate_id(thread_id).is_err() {
                        return false;
                    }
                    let path = self.restart_runs_dir.join(format!("{thread_id}.json"));
                    self.reconcile_or_defer_recorded_run(thread_id, &path, now)
                })
            });
            if !orphan.thread_ids.is_empty() {
                retry.insert(root.clone());
            }
        }
        for mut run in self.list_delegates()? {
            let root = crate::schedules::schedule_delegate_root(&run.id);
            if run.state.is_terminal() || !orphans.contains_key(root) {
                continue;
            }
            if live_schedules.is_live_delegate(&run.id) {
                retry.insert(root.to_owned());
            } else if let Err(error) = self.reconcile_delegate(&mut run, now) {
                eprintln!("warning: delegate run recovery failed: {error}");
                retry.insert(crate::schedules::schedule_delegate_root(&run.id).to_owned());
            }
        }
        Ok(retry)
    }

    fn reconcile_recorded_run(
        &self,
        thread_id: &str,
        path: &Path,
        now: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        let thread_path = self.thread_path(thread_id)?;
        let Some(mut record) = self.read_recorded_run(path)? else {
            return Ok(());
        };
        let source = record.runs.last_mut().expect("validated restart history");
        if source.status != RunStatus::Running {
            return Ok(());
        }
        let source_id = source.id.clone();
        let preferences = self.read_preferences(thread_id)?;
        let thread = match self.read_thread_record(thread_id, &thread_path) {
            Ok((thread, _)) => thread,
            Err(StoreError::NotFound(_)) => return Ok(()),
            Err(error) => return Err(error),
        };
        source.status = RunStatus::Interrupted;
        source.completed_at_ms = Some(now.timestamp_millis());
        let input = RestartInput {
            thread: ThreadState {
                id: thread_id.into(),
                archived: thread.archived,
                settled_override: preferences.settled_override,
                snoozed_until_ms: preferences.snoozed_until_ms,
                ..ThreadState::default()
            },
            runs: record.runs,
            live: LiveEvidence {
                provider_instance_matches: true,
                recorded_checkpoint: true,
                ..LiveEvidence::default()
            },
            stop: StopEvidence::default(),
            continuation_already_sent: false,
            source_is_maintenance_command: false,
            process_loss_count: None,
        };
        let decision = decide(&input, now.timestamp_millis());
        if matches!(decision, Decision::Skip(_)) {
            return Ok(());
        }
        // A later user/assistant message or a cleared transcript supersedes the record.
        let thread = self.load_thread(thread_id, &thread_path)?;
        let latest_turn_message = thread
            .messages
            .iter()
            .rev()
            .find(|msg| matches!(msg.role.as_str(), "user" | "assistant"));
        if latest_turn_message.is_none_or(|msg| msg.id != source_id) {
            return Ok(());
        }
        match decision {
            Decision::Resume(plan) => {
                self.append_restart_note(
                    thread_id,
                    &plan.message_id,
                    RESUME_NOTE,
                    Some(serde_json::to_value(&plan).map_err(io::Error::other)?),
                    now,
                )?;
                record = RecordedRun {
                    runs: input.runs,
                    continuation: Some(plan),
                };
                Self::write_recorded_run(path, &record)
            }
            Decision::MarkFailed { run_id, reason } => {
                let mut runs = input.runs;
                runs.last_mut().expect("validated restart history").status = RunStatus::Failed;
                record = RecordedRun {
                    runs,
                    continuation: None,
                };
                Self::write_recorded_run(path, &record)?;
                self.append_restart_note(
                    thread_id,
                    &run_id,
                    FAILED_NOTE,
                    Some(serde_json::json!({"reason": reason})),
                    now,
                )
            }
            Decision::Skip(_) => Ok(()),
        }
    }

    fn append_restart_note(
        &self,
        thread_id: &str,
        key: &str,
        content: &str,
        metadata: Option<serde_json::Value>,
        now: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        // Thread message IDs are path-safe and length-limited. Keep the exact
        // continuation IDs in metadata and use a deterministic safe log key.
        let id = restart_id("restart_", key);
        match self.append_message_locked(
            thread_id,
            id,
            "system".into(),
            content.into(),
            None,
            false,
            Some("restart_continuation".into()),
            metadata,
            now,
        ) {
            Ok(_) | Err(StoreError::AlreadyExists(_)) => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn reconcile_delegate(
        &self,
        run: &mut DelegateRun,
        now: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        // Launch acquires this lease under thread_lock, before spawning.
        if crate::storage::is_locked(&self.delegate_live_path(&run.id)?)? {
            return Ok(());
        }
        // A cancel requested before the owner died is honored, never resumed.
        if self.cancel_if_requested(run, now)? {
            return Ok(());
        }
        let parent_path = self.thread_path(&run.parent_thread_id)?;
        let (parent, _) = match self.read_thread_record(&run.parent_thread_id, &parent_path) {
            Ok(parent) => parent,
            Err(StoreError::NotFound(_)) => return Ok(()),
            Err(error) => return Err(error),
        };
        let preferences = self.read_preferences(&parent.id)?;
        let child_id = restart_id("delegate_recovery_", &run.id);
        let child_path = self.thread_path(&child_id)?;
        let (child_archived, child_exists) = match self.read_thread_record(&child_id, &child_path) {
            Ok((child, _)) if child.role.as_deref() == Some(DELEGATE_RECOVERY_ROLE) => {
                (child.archived, true)
            }
            Ok(_) => return Err(StoreError::AlreadyExists(format!("thread {child_id}"))),
            Err(StoreError::NotFound(_)) => (false, false),
            Err(error) => return Err(error),
        };
        let child_preferences = self.read_preferences(&child_id)?;
        let input = RestartInput {
            thread: ThreadState {
                id: child_id.clone(),
                archived: parent.archived || child_archived,
                settled_override: preferences.settled_override
                    || child_preferences.settled_override,
                snoozed_until_ms: preferences
                    .snoozed_until_ms
                    .max(child_preferences.snoozed_until_ms),
                parent: Some(ParentLink {
                    parent_thread_id: parent.id,
                    task_active: true,
                    parent_stop_requested: false,
                }),
                ..ThreadState::default()
            },
            runs: vec![RunRecord {
                id: run.id.clone(),
                status: RunStatus::Interrupted,
                requested_at_ms: DateTime::parse_from_rfc3339(&run.updated_at)
                    .map_err(io::Error::other)?
                    .timestamp_millis(),
                completed_at_ms: Some(now.timestamp_millis()),
                restart_continuation_of: None,
                started: run.state == DelegateState::Working,
                latest_turn: None,
            }],
            live: LiveEvidence {
                provider_instance_matches: true,
                // Only a started child with a saved workspace has progress the
                // operator can inspect. A legacy run without one cannot resume.
                recorded_checkpoint: run.state == DelegateState::Working && run.worktree.is_some(),
                ..LiveEvidence::default()
            },
            stop: StopEvidence::default(),
            continuation_already_sent: run.restart_continuation.is_some(),
            source_is_maintenance_command: false,
            process_loss_count: None,
        };
        run.summary = Some(match decide(&input, now.timestamp_millis()) {
            Decision::Resume(plan) => {
                if !child_exists {
                    self.create_thread_locked(
                        NewThread {
                            id: Some(child_id.clone()),
                            title: "Interrupted delegate".into(),
                            provider: run.provider.clone(),
                            model: run.model.clone(),
                            project_id: None,
                        },
                        Some(DELEGATE_RECOVERY_ROLE.into()),
                        Vec::new(),
                        now,
                    )?;
                }
                self.append_restart_note(
                    &child_id,
                    &plan.message_id,
                    RESUME_NOTE,
                    Some(serde_json::to_value(&plan).map_err(io::Error::other)?),
                    now,
                )?;
                run.restart_continuation = Some(plan);
                RESUME_NOTE.into()
            }
            Decision::MarkFailed { reason: FailReason::NotResumable, .. } => {
                "The daemon stopped before the delegate completed. No restart checkpoint is available.".into()
            }
            Decision::MarkFailed { .. } => FAILED_NOTE.into(),
            Decision::Skip(_) => return Ok(()),
        });
        run.state = DelegateState::Failed;
        run.updated_at = now.to_rfc3339();
        self.write_delegate(run, true)
    }
}

#[cfg(test)]
#[path = "tests/restart.rs"]
mod tests;
