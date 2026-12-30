#![forbid(unsafe_code)]

use super::*;
use super::continuation_gate::{self, HELD_NOTE};
use crate::web_host_routes::durable_turn::{LineageEvent, LineageRecord};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use crate::restart_continuation::{
    DEFAULT_MAX_CONSECUTIVE_RESTARTS, Decision, FailReason, LiveEvidence,
    ParentLink, RestartInput, RunRecord, RunStatus, StopEvidence, ThreadState, decide,
};

const DELEGATE_RECOVERY_ROLE: &str = "delegate-recovery";

fn restart_id(prefix: &str, key: &str) -> String {
    let digest = format!("{:x}", Sha256::digest(key.as_bytes()));
    format!("{prefix}{}", &digest[..MAX_ID_LEN - prefix.len()])
}
const RESUME_NOTE: &str =
    "The daemon stopped during the previous turn. Review its progress before continuing.";
const FAILED_NOTE: &str =
    "The daemon stopped during this turn too many times. The interrupted run was marked failed.";

impl DelegateRun {
    pub(crate) const UNCERTAIN_LAUNCH_SUMMARY: &str =
        "Daemon stopped during launch. Worker execution is uncertain.";
}

fn fail_reason(reason: FailReason) -> String {
    serde_json::to_value(reason)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| "failed".into())
}

impl ThreadStore {
    pub(crate) fn begin_recorded_run(
        &self,
        thread_id: &str,
        message_id: String,
        now: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        validate_id(thread_id)?;
        validate_id(&message_id)?;
        let lineage = self.lineage()?;
        let _guard = self.thread_lock()?;
        let (mut runs, predecessor) = self
            .read_recorded_run(&lineage, thread_id)?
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
            &lineage,
            thread_id,
            &LineageRecord {
                runs,
                continuation: None,
                halt_reason: None,
            },
            None,
        )
    }

    pub(crate) fn finish_recorded_run(
        &self,
        thread_id: &str,
        status: RunStatus,
        now: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        validate_id(thread_id)?;
        let lineage = self.lineage()?;
        let _guard = self.thread_lock()?;
        if let Some(mut record) = self.read_recorded_run(&lineage, thread_id)?
            && let Some(run) = record.runs.last_mut()
            && run.status == RunStatus::Running
        {
            run.status = status;
            run.completed_at_ms = Some(now.timestamp_millis());
            Self::write_recorded_run(&lineage, thread_id, &record, None)?;
        }
        Ok(())
    }

    /// Reconcile persisted work before serving session requests. Recovery only reads
    /// bounded local records and never starts a provider process.
    pub(crate) fn reconcile_interrupted_runs(&self, now: DateTime<Utc>) -> Result<(), StoreError> {
        let live_refills = crate::backlog::reconcile_refills(self)?;
        let lineage = self.lineage()?;
        let _guard = self.thread_lock()?;
        // Probe live `.started` locks after acquiring `thread_lock` so a concurrent
        // shared-state daemon cannot create a delegate between the claim snapshot and scan.
        let live_schedules =
            crate::schedules::live_schedule_claims(self.state_dir(), &Default::default());
        let legacy: HashSet<_> = self.legacy_restart_threads()?.into_iter().collect();
        for thread_id in self.unsettled_restart_threads(&lineage, &legacy)? {
            self.reconcile_or_defer_recorded_run(&thread_id, now, legacy.contains(&thread_id));
        }
        let delegates = self.list_delegates()?;
        let terminal = delegates.iter().filter(|r| r.state.is_terminal()).map(|r| r.id.as_str());
        if let Err(error) = lineage.prune_events(terminal) {
            eprintln!("warning: turn event retention deferred: {error}");
        }
        for mut run in delegates {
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
    fn reconcile_or_defer_recorded_run(&self, id: &str, now: DateTime<Utc>, legacy: bool) -> bool {
        match self.has_active_thread_prompt_lock(id) {
            Ok(true) => return true,
            Ok(false) => {}
            Err(error) => {
                eprintln!("warning: thread prompt lock probe failed for {id}: {error}");
                return true;
            }
        }
        if let Err(error) = self.reconcile_recorded_run(id, now, legacy) {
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
        claim_log: &crate::logging::LogThrottle,
    ) -> Result<BTreeSet<String>, StoreError> {
        let sessions_dir = state_dir.join(super::model::SESSIONS_DIR);
        match fs::symlink_metadata(&sessions_dir) {
            Ok(meta) if !crate::storage::is_reparse_or_symlink(&meta) && meta.is_dir() => {}
            Ok(_) => return Err(StoreError::Io(crate::storage::invalid("invalid sessions dir"))),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
            Err(err) => return Err(err.into()),
        }
        let store = Self::open(state_dir)?;
        store.reconcile_orphaned_schedule_runs(orphans, now, claim_log)
    }

    fn reconcile_orphaned_schedule_runs(
        &self,
        orphans: &mut BTreeMap<String, crate::schedules::RecoveredOrphan>,
        now: DateTime<Utc>,
        claim_log: &crate::logging::LogThrottle,
    ) -> Result<BTreeSet<String>, StoreError> {
        // Connect before `thread_lock`; each reconcile below reuses the handle.
        self.lineage()?;
        let _guard = self.thread_lock()?;
        let live_schedules = crate::schedules::live_schedule_claims(self.state_dir(), claim_log);
        let mut retry = BTreeSet::new();
        let mut deferred = BTreeMap::new();
        orphans.retain(|_, orphan| live_schedules.retain_outstanding(orphan));
        for (root, orphan) in orphans.iter_mut() {
            orphan.thread_ids.retain(|thread_id| {
                *deferred.entry(thread_id.clone()).or_insert_with(|| {
                    if validate_id(thread_id).is_err() {
                        return false;
                    }
                    self.reconcile_or_defer_recorded_run(thread_id, now, true)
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
        now: DateTime<Utc>,
        legacy: bool,
    ) -> Result<(), StoreError> {
        let thread_path = self.thread_path(thread_id)?;
        let lineage = self.lineage()?;
        let Some(mut record) = self.load_restart_run(&lineage, thread_id, legacy)? else {
            return Ok(());
        };
        let source = record.runs.last_mut().expect("validated restart history");
        if source.status != RunStatus::Running {
            return self.repair_halted_restart_note(&lineage, thread_id, &thread_path, &record, now);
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
            let mut runs = input.runs;
            if latest_turn_message.is_some_and(|msg| msg.role == "assistant")
                && thread.messages.iter().any(|msg| msg.id == source_id)
            {
                runs.last_mut().expect("validated restart history").status = RunStatus::Completed;
            }
            record = LineageRecord {
                runs,
                continuation: None,
                halt_reason: None,
            };
            return Self::write_recorded_run(&lineage, thread_id, &record, None);
        }
        let gate = continuation_gate::evaluate(self.state_dir(), &thread.provider);
        let halted = LineageEvent::Halted {
            quota_pct: gate.quota_pct,
            provider: &thread.provider,
        };
        match decision {
            // A hold or the quota cap leaves the run interrupted, with no continuation.
            Decision::Resume(_) if gate.blocked.is_some() => {
                let reason = gate.blocked.unwrap_or_default();
                record = LineageRecord {
                    runs: input.runs,
                    continuation: None,
                    halt_reason: Some(reason.to_owned()),
                };
                Self::write_recorded_run(&lineage, thread_id, &record, Some(halted))?;
                self.append_restart_note(
                    thread_id,
                    &format!("held:{source_id}"),
                    HELD_NOTE,
                    Some(serde_json::json!({"reason": reason, "quota_pct": gate.quota_pct})),
                    now,
                )?;
                lineage.mark_halt_notified(thread_id, &source_id).map_err(io::Error::other)?;
                Ok(())
            }
            Decision::Resume(plan) => {
                self.append_restart_note(
                    thread_id,
                    &plan.message_id,
                    RESUME_NOTE,
                    Some(serde_json::to_value(&plan).map_err(io::Error::other)?),
                    now,
                )?;
                record = LineageRecord {
                    runs: input.runs,
                    continuation: Some(plan),
                    halt_reason: None,
                };
                Self::write_recorded_run(&lineage, thread_id, &record, Some(LineageEvent::Scheduled))
            }
            Decision::MarkFailed { run_id, reason } => {
                let mut runs = input.runs;
                runs.last_mut().expect("validated restart history").status = RunStatus::Failed;
                record = LineageRecord {
                    runs,
                    continuation: None,
                    halt_reason: Some(fail_reason(reason)),
                };
                Self::write_recorded_run(&lineage, thread_id, &record, Some(halted))?;
                self.append_restart_note(
                    thread_id,
                    &run_id,
                    FAILED_NOTE,
                    Some(serde_json::json!({"reason": reason})),
                    now,
                )?;
                lineage.mark_halt_notified(thread_id, &source_id).map_err(io::Error::other)?;
                Ok(())
            }
            Decision::Skip(_) => Ok(()),
        }
    }

    fn repair_halted_restart_note(
        &self,
        lineage: &crate::web_host_routes::durable_turn::Lineage,
        thread_id: &str,
        thread_path: &Path,
        record: &LineageRecord,
        now: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        let Some(reason) = record.halt_reason.as_deref() else {
            return Ok(());
        };
        let source = record.runs.last().expect("validated restart history");
        let (key, content, is_failed) = match source.status {
            RunStatus::Interrupted => (format!("held:{}", source.id), HELD_NOTE, false),
            RunStatus::Failed => (source.id.clone(), FAILED_NOTE, true),
            _ => return Ok(()),
        };
        let thread = match self.load_thread(thread_id, thread_path) {
            Ok(thread) => thread,
            Err(StoreError::NotFound(_)) => return Ok(()),
            Err(error) => return Err(error),
        };
        let note_id = restart_id("restart_", &key);
        if thread.messages.iter().any(|msg| msg.id == note_id) {
            lineage.mark_halt_notified(thread_id, &source.id).map_err(io::Error::other)?;
            return Ok(());
        }
        let latest_turn_message = thread
            .messages
            .iter()
            .rev()
            .find(|msg| matches!(msg.role.as_str(), "user" | "assistant"));
        if latest_turn_message.is_none_or(|msg| msg.id != source.id) {
            return Ok(());
        }
        let metadata = if is_failed {
            Some(serde_json::json!({"reason": reason}))
        } else {
            let quota_pct = lineage
                .recorded_continuation_event(thread_id, &source.id)
                .map_err(|error| StoreError::Io(io::Error::other(error)))?
                .and_then(|(_, payload)| payload)
                .and_then(|payload| payload.get("quota_pct").and_then(serde_json::Value::as_f64));
            Some(serde_json::json!({"reason": reason, "quota_pct": quota_pct}))
        };
        self.append_restart_note(thread_id, &key, content, metadata, now)?;
        lineage.mark_halt_notified(thread_id, &source.id).map_err(io::Error::other)?;
        Ok(())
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

    fn ensure_delegate_recovery_child(
        &self,
        child_id: &str,
        child_path: &Path,
        child_exists: bool,
        run: &DelegateRun,
        now: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        let messages_path = self.messages_path(child_id);
        let messages_exists = crate::storage::regular_exists_no_follow(&messages_path)?;
        let messages_empty = messages_exists
            && fs::metadata(&messages_path)
                .map(|meta| meta.len() == 0)
                .unwrap_or(false);
        if !child_exists && messages_exists && !messages_empty {
            return Err(StoreError::Corrupt(
                "delegate recovery log exists without thread metadata".into(),
            ));
        }
        let child_log_missing_or_empty = child_exists && (!messages_exists || messages_empty);
        if child_log_missing_or_empty {
            crate::storage::remove_if_present(child_path)?;
            crate::storage::remove_if_present(&messages_path)?;
        }
        if !child_exists || child_log_missing_or_empty {
            self.create_thread_locked(
                NewThread {
                    id: Some(child_id.to_owned()),
                    title: "Interrupted delegate".into(),
                    provider: run.provider.clone(),
                    model: run.model.clone(),
                    project_id: None,
                },
                Some(DELEGATE_RECOVERY_ROLE.into()),
                Vec::new(),
                now,
            )?;
            self.copy_permission_ceiling_locked(&run.parent_thread_id, child_id)?;
        }
        Ok(())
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
        // A staggered launch has no checkpoint to resume. Parent snooze and
        // settlement preferences must not leave an ownerless reservation alive.
        if run.state == DelegateState::Starting {
            if self.read_delegate_file(&run.id, &self.delegate_path(&run.id)?)?.awaiting_launch {
                return self.fail_start_locked(run, "Daemon stopped before worker startup.", now);
            }
            // The child may have consumed its prompt before Working was written.
            *run = self.transition_locked(
                &run.id, DelegateState::Failed,
                Some(DelegateRun::UNCERTAIN_LAUNCH_SUMMARY.into()),
                None, now,
            )?;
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
        // If a previous recovery already committed its lifecycle event before the
        // delegate envelope was written, finish writing the envelope from that
        // decision of record instead of re-evaluating or duplicating the event.
        if let Some((kind, payload)) = self
            .lineage()?
            .recorded_continuation_event(&child_id, &run.id)
            .map_err(|error| StoreError::Io(io::Error::other(error)))?
        {
            if kind == "continuation_halted" {
                let reason = payload
                    .as_ref()
                    .and_then(|value| value.get("reason"))
                    .and_then(serde_json::Value::as_str);
                let summary = match reason {
                    Some("not_resumable") => {
                        "The daemon stopped before the delegate completed. No restart checkpoint is available."
                    }
                    Some("provider_hold" | "quota_cap" | "hold_state_unreadable") => HELD_NOTE,
                    _ => FAILED_NOTE,
                };
                run.restart_continuation = None;
                run.summary = Some(summary.into());
                run.state = DelegateState::Failed;
                run.updated_at = now.to_rfc3339();
                return self.write_delegate(run, true);
            }
            if kind == "continuation_scheduled" {
                let plan_from_event: Option<crate::restart_continuation::ContinuationPlan> = payload
                    .as_ref()
                    .and_then(|value| value.get("plan"))
                    .and_then(|value| serde_json::from_value(value.clone()).ok());
                let plan_from_child = self
                    .load_thread(&child_id, &child_path)
                    .ok()
                    .and_then(|child| {
                        child.messages.into_iter().rev().find_map(|msg| {
                            (msg.kind.as_deref() == Some("restart_continuation"))
                                .then_some(msg.metadata)
                                .flatten()
                                .and_then(|meta| serde_json::from_value(meta).ok())
                        })
                    });
                if let Some(plan) = plan_from_event.or(plan_from_child) {
                    let child_exists = match self.read_thread_record(&child_id, &child_path) {
                        Ok((child, _)) if child.role.as_deref() == Some(DELEGATE_RECOVERY_ROLE) => {
                            true
                        }
                        Ok(_) => {
                            return Err(StoreError::AlreadyExists(format!("thread {child_id}")));
                        }
                        Err(StoreError::NotFound(_)) => false,
                        Err(error) => return Err(error),
                    };
                    self.ensure_delegate_recovery_child(
                        &child_id,
                        &child_path,
                        child_exists,
                        run,
                        now,
                    )?;
                    self.append_restart_note(
                        &child_id,
                        &plan.message_id,
                        RESUME_NOTE,
                        Some(serde_json::to_value(&plan).map_err(io::Error::other)?),
                        now,
                    )?;
                    run.restart_continuation = Some(plan);
                    run.summary = Some(RESUME_NOTE.into());
                    run.state = DelegateState::Failed;
                    run.updated_at = now.to_rfc3339();
                    return self.write_delegate(run, true);
                }
                // Event exists with no recoverable plan: settle without duplicating the event.
                run.restart_continuation = None;
                run.summary = Some(FAILED_NOTE.into());
                run.state = DelegateState::Failed;
                run.updated_at = now.to_rfc3339();
                return self.write_delegate(run, true);
            }
        }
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
        let gate = continuation_gate::evaluate(self.state_dir(), &run.provider);
        let halted = |reason: &str| {
            self.lineage()?
                .record_event(
                    &child_id,
                    &run.id,
                    Some(reason),
                    LineageEvent::Halted {
                        quota_pct: gate.quota_pct,
                        provider: &run.provider,
                    },
                )
                .map_err(|error| StoreError::Io(io::Error::other(error)))
        };
        let summary = match decide(&input, now.timestamp_millis()) {
            Decision::Resume(_) if gate.blocked.is_some() => {
                halted(gate.blocked.unwrap_or_default())?;
                HELD_NOTE.into()
            }
            Decision::Resume(plan) => {
                self.ensure_delegate_recovery_child(&child_id, &child_path, child_exists, run, now)?;
                self.append_restart_note(
                    &child_id,
                    &plan.message_id,
                    RESUME_NOTE,
                    Some(serde_json::to_value(&plan).map_err(io::Error::other)?),
                    now,
                )?;
                self.lineage()?
                    .record_event(
                        &child_id,
                        &run.id,
                        None,
                        LineageEvent::ScheduledWithPlan(&plan),
                    )
                    .map_err(|error| StoreError::Io(io::Error::other(error)))?;
                run.restart_continuation = Some(plan);
                RESUME_NOTE.into()
            }
            Decision::MarkFailed { reason: FailReason::NotResumable, .. } => {
                halted(&fail_reason(FailReason::NotResumable))?;
                "The daemon stopped before the delegate completed. No restart checkpoint is available.".into()
            }
            Decision::MarkFailed { reason, .. } => {
                halted(&fail_reason(reason))?;
                FAILED_NOTE.into()
            }
            Decision::Skip(_) => return Ok(()),
        };
        run.summary = Some(summary);
        run.state = DelegateState::Failed;
        run.updated_at = now.to_rfc3339();
        self.write_delegate(run, true)
    }
}

#[cfg(test)]
#[path = "tests/restart.rs"]
mod tests;
