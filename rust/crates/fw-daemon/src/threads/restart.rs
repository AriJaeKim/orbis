#![forbid(unsafe_code)]

use super::*;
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
        let live_schedules = crate::schedules::live_schedule_claims(self.state_dir()).map_err(
            |err| StoreError::Io(io::Error::other(format!("schedule claim recovery failed: {err}"))),
        )?;
        let _guard = self.thread_lock()?;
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
                    if live_schedules.threads.contains(thread_id) {
                        continue;
                    }
                    match self.has_active_thread_prompt_lock(thread_id) {
                        Ok(true) => continue,
                        Ok(false) => {}
                        Err(error) => {
                            eprintln!(
                                "warning: thread prompt lock probe failed for {thread_id}: {error}"
                            );
                            continue;
                        }
                    }
                    if let Err(error) = self.reconcile_recorded_run(thread_id, &path, now) {
                        eprintln!("warning: recorded run recovery failed: {error}");
                    }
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
mod tests {
    use super::*;
    use crate::restart_continuation::{
        CONTINUATION_COMMAND_PREFIX, CONTINUATION_MESSAGE_PREFIX, CRASH_LOOP_WINDOW_MS,
    };

    const THREAD: &str = "recovery-thread";
    const CHILD: &str = "recovery-child";

    struct Fixture {
        root: PathBuf,
        store: ThreadStore,
        now: DateTime<Utc>,
    }

    impl Fixture {
        fn new() -> Self {
            let root = crate::storage::tests::temp_root("fw-restart-runs");
            let store = ThreadStore::open(&root).unwrap();
            let now = Utc::now();
            store
                .create_thread(
                    NewThread {
                        id: Some(THREAD.into()),
                        title: "Recovery thread".into(),
                        provider: "codex".into(),
                        model: "gpt-5.3-codex".into(),
                        project_id: None,
                    },
                    now,
                )
                .unwrap();
            Self { root, store, now }
        }

        fn start(&mut self) -> String {
            self.now += chrono::Duration::milliseconds(1);
            let (message, _) = self
                .store
                .append_message(
                    THREAD,
                    NewMessage {
                        id: None,
                        role: "user".into(),
                        content: "Review this workspace".into(),
                        finish_reason: None,
                        partial: false,
                    },
                    self.now,
                )
                .unwrap();
            self.store
                .begin_recorded_run(THREAD, message.id.clone(), self.now)
                .unwrap();
            message.id
        }

        fn boot(&mut self) {
            self.now += chrono::Duration::milliseconds(1);
            self.store = ThreadStore::open(&self.root).unwrap();
            self.store.reconcile_interrupted_runs(self.now).unwrap();
        }

        fn record(&self) -> RecordedRun {
            self.store
                .read_recorded_run(&self.store.restart_runs_dir.join(format!("{THREAD}.json")))
                .unwrap()
                .unwrap()
        }

        fn thread(&self) -> ThreadRecord {
            self.store.get_thread(THREAD).unwrap()
        }

        fn delegate(&self, id: &str, worktree: Option<String>) {
            self.store
                .create_delegate(
                    NewDelegate {
                        id: Some(id.into()),
                        parent_thread_id: THREAD.into(),
                        provider: "codex".into(),
                        model: "gpt-5.3-codex".into(),
                        worktree,
                    },
                    self.now,
                )
                .unwrap();
            self.store
                .transition_delegate(id, DelegateState::Working, None, self.now)
                .unwrap();
        }
    }

    #[test]
    fn boot_with_no_interrupted_runs_keeps_existing_state() {
        let mut fixture = Fixture::new();
        let before = fixture.thread();
        fixture.boot();
        assert_eq!(fixture.thread(), before);
        assert!(!fixture.store.restart_runs_dir.exists());
    }

    #[test]
    fn interrupted_recorded_run_gets_one_durable_continuation() {
        let mut fixture = Fixture::new();
        let source_id = fixture.start();
        fixture.boot();
        fixture.boot();
        let record = fixture.record();
        let plan = record.continuation.unwrap();
        assert_eq!(plan.thread_id, THREAD);
        assert_eq!(plan.source_run_id, source_id);
        assert_eq!(
            plan.message_id,
            format!("{CONTINUATION_MESSAGE_PREFIX}{source_id}")
        );
        assert_eq!(
            plan.command_id,
            format!("{CONTINUATION_COMMAND_PREFIX}{source_id}")
        );
        let thread = fixture.thread();
        assert_eq!(thread.messages.len(), 2);
        assert_eq!(
            thread.messages[1].metadata,
            Some(serde_json::to_value(plan).unwrap())
        );
    }

    #[test]
    fn crash_loop_at_cap_marks_run_failed_and_stays_failed() {
        let mut fixture = Fixture::new();
        for _ in 0..DEFAULT_MAX_CONSECUTIVE_RESTARTS {
            fixture.start();
            fixture.boot();
            assert!(fixture.record().continuation.is_some());
        }
        let capped_id = fixture.start();
        fixture.boot();
        let before = fixture.thread();
        fixture.boot();
        let record = fixture.record();
        let run = record.runs.last().unwrap();
        assert_eq!(run.id, capped_id);
        assert_eq!(run.status, RunStatus::Failed);
        assert!(record.continuation.is_none());
        let failure = before.messages.last().unwrap();
        assert_eq!(failure.content, FAILED_NOTE);
        assert_eq!(
            failure.metadata,
            Some(serde_json::json!({"reason": "crash_loop_halted"}))
        );
        assert_eq!(fixture.thread(), before);
    }

    #[test]
    fn old_crashes_age_out_of_the_live_chain() {
        let mut fixture = Fixture::new();
        for _ in 0..DEFAULT_MAX_CONSECUTIVE_RESTARTS {
            fixture.start();
            fixture.boot();
        }
        fixture.now += chrono::Duration::milliseconds(CRASH_LOOP_WINDOW_MS);
        fixture.start();
        fixture.boot();
        assert!(fixture.record().continuation.is_some());
    }

    #[test]
    fn archived_settled_snoozed_or_cancelled_threads_get_no_note() {
        for status in [RunStatus::Completed, RunStatus::Cancelled] {
            let mut fixture = Fixture::new();
            fixture.start();
            fixture
                .store
                .finish_recorded_run(THREAD, status, fixture.now)
                .unwrap();
            let before = fixture.thread();
            fixture.boot();
            assert_eq!(fixture.thread(), before);
            assert!(fixture.record().continuation.is_none());
            assert_eq!(fixture.record().runs[0].status, status);
        }

        for preferences in [
            ThreadPreferences {
                archived: true,
                ..ThreadPreferences::default()
            },
            ThreadPreferences {
                settled_override: true,
                ..ThreadPreferences::default()
            },
            ThreadPreferences {
                snoozed_until_ms: Some(i64::MAX),
                ..ThreadPreferences::default()
            },
        ] {
            let mut fixture = Fixture::new();
            fixture.start();
            atomic(
                &fixture.store.preferences_path(THREAD),
                &serde_json::to_vec(&preferences).unwrap(),
                None,
            )
            .unwrap();
            let before = fixture.thread();
            fixture.boot();
            assert_eq!(fixture.thread(), before);
            assert!(fixture.record().continuation.is_none());
            assert_eq!(fixture.record().runs[0].status, RunStatus::Running);
        }
    }

    #[test]
    fn delegated_child_checkpoint_stays_in_child_record() {
        let mut fixture = Fixture::new();
        fixture.delegate(CHILD, Some(fixture.root.to_string_lossy().into_owned()));
        fixture.delegate("legacy-child", None);
        fixture.delegate("cancelled-child", None);
        fixture
            .store
            .transition_delegate(
                "cancelled-child",
                DelegateState::Cancelled,
                None,
                fixture.now,
            )
            .unwrap();
        let parent = fixture.thread();
        fixture.boot();
        let child = fixture.store.get_delegate(CHILD).unwrap();
        let plan = child.restart_continuation.as_ref().unwrap();
        assert_ne!(plan.thread_id, THREAD);
        let child_thread = fixture.store.get_thread(&plan.thread_id).unwrap();
        assert_eq!(child_thread.messages.len(), 1);
        assert_eq!(
            child_thread.messages[0].metadata,
            Some(serde_json::to_value(plan).unwrap())
        );
        assert_eq!(plan.source_run_id, CHILD);
        assert_eq!(
            plan.command_id,
            format!("{CONTINUATION_COMMAND_PREFIX}{CHILD}")
        );
        let legacy = fixture.store.get_delegate("legacy-child").unwrap();
        assert_eq!(legacy.state, DelegateState::Failed);
        assert!(legacy.restart_continuation.is_none());
        let cancelled = fixture.store.get_delegate("cancelled-child").unwrap();
        assert_eq!(cancelled.state, DelegateState::Cancelled);
        assert!(cancelled.restart_continuation.is_none());
        fixture.boot();
        assert_eq!(fixture.store.get_delegate(CHILD).unwrap(), child);
        assert_eq!(fixture.thread(), parent);
    }

    #[test]
    fn reconcile_preserves_live_dev_schedule_delegates_and_thread_runs_until_claims_release() {
        use crate::schedules::{
            CreateScheduleRequest, DueScheduleRun, ExecutionMode, ScheduleAccess,
            ScheduleCadence, ScheduleDispatcher, SCHEDULES_FILE_NAME,
        };

        struct NoopExec;
        impl ScheduleDispatcher for NoopExec {
            fn durable_claim(&self) -> bool { true }
            fn dispatch(&self, _: &DueScheduleRun) -> Result<String, String> { Ok("ok".into()) }
        }

        let mut fixture = Fixture::new();
        let now_ms = fixture.now.timestamp_millis();
        let dev_access =
            ScheduleAccess::open_with_dispatcher(&fixture.root, Box::new(NoopExec)).into_edit_only();
        let dev = dev_access.manual_run_service().unwrap();
        let make_sched = |name: &str, mode: ExecutionMode, target: &str| {
            dev.store()
                .create(
                    CreateScheduleRequest {
                        route: Default::default(),
                        actions_mode: Default::default(),
                        backlog_repo: None,
                        core_id: None,
                        name: name.into(),
                        prompt: "work".into(),
                        cadence: ScheduleCadence::Interval { interval_secs: 3600 },
                        category: None,
                        execution_mode: mode,
                        use_schedule_provider: false,
                        target_thread_id: Some(target.into()),
                        provider: Some("codex".into()),
                        model: None,
                        compute: None,
                        reasoning_effort: None,
                        max_iterations: None,
                        status: None,
                        timezone: None,
                    },
                    now_ms,
                )
                .unwrap()
        };

        // 1. Live DEV Delegate schedule claim protects root + failover delegates.
        let del_sched = make_sched("dev-del", ExecutionMode::Delegate, THREAD);
        let del_rec = dev.request_manual_run(&del_sched.id, now_ms + 1).unwrap();
        let root_id = crate::execution_journal::schedule_root(&del_rec.run_history[0].occurrence_id);
        let failover_id = format!("{root_id}-cloud-1");
        fixture.delegate(&root_id, None);
        fixture.delegate(&failover_id, None);
        fixture.delegate("stale-unclaimed-child", None);

        // 2. Live DEV Console schedule claim protects THREAD's restart record.
        let con_sched = make_sched("dev-con", ExecutionMode::Console, THREAD);
        dev.request_manual_run(&con_sched.id, now_ms + 2).unwrap();
        let live_msg = fixture.start();

        // 3. Live cross-process prompt lock (non-scheduled) protects LOCKED_THREAD; STALE_THREAD is unclaimed.
        const LOCKED_THREAD: &str = "locked-thread";
        const STALE_THREAD: &str = "stale-thread";
        for id in [LOCKED_THREAD, STALE_THREAD] {
            fixture
                .store
                .create_thread(
                    NewThread {
                        id: Some(id.into()),
                        title: id.into(),
                        provider: "codex".into(),
                        model: "gpt-5.3-codex".into(),
                        project_id: None,
                    },
                    fixture.now,
                )
                .unwrap();
            let (msg, _) = fixture
                .store
                .append_message(
                    id,
                    NewMessage {
                        id: None,
                        role: "user".into(),
                        content: "turn".into(),
                        finish_reason: None,
                        partial: false,
                    },
                    fixture.now,
                )
                .unwrap();
            fixture.store.begin_recorded_run(id, msg.id, fixture.now).unwrap();
        }
        let prompt_lock = fixture
            .store
            .try_lock_thread_prompt(LOCKED_THREAD)
            .unwrap()
            .expect("live cross-process thread prompt lock");

        // PROD restart while DEV holds its claims & prompt lock.
        fixture.boot();
        assert_eq!(fixture.store.get_delegate(&root_id).unwrap().state, DelegateState::Working);
        assert_eq!(fixture.store.get_delegate(&failover_id).unwrap().state, DelegateState::Working);
        assert_eq!(fixture.store.get_delegate("stale-unclaimed-child").unwrap().state, DelegateState::Failed);
        assert_eq!(fixture.record().runs[0].status, RunStatus::Running);
        assert_eq!(fixture.thread().messages[0].id, live_msg);
        assert_eq!(fixture.store.get_thread(LOCKED_THREAD).unwrap().messages.len(), 1);
        assert_eq!(fixture.store.get_thread(STALE_THREAD).unwrap().messages.len(), 2);

        // Drop DEV service (releases .started locks) & prompt lock -> subsequent restart reconciles cleanly.
        drop(dev_access);
        drop(prompt_lock);
        assert!(fixture.root.join(SCHEDULES_FILE_NAME).is_file());
        fixture.boot();
        assert_eq!(fixture.store.get_delegate(&root_id).unwrap().state, DelegateState::Failed);
        assert_eq!(fixture.store.get_delegate(&failover_id).unwrap().state, DelegateState::Failed);
        assert_eq!(fixture.record().runs[0].status, RunStatus::Interrupted);
        assert_eq!(fixture.store.get_thread(LOCKED_THREAD).unwrap().messages.len(), 2);
    }
}
