use super::*;

#[derive(Clone, Debug)]
pub(super) struct ClaimedHookTimer {
    pub(super) record: HookTimerRecord,
    pub(super) run_number: u64,
    claimed_at_ms: i64,
    prev_status: HookTimerStatus,
    prev_next_run_at_ms: Option<i64>,
    prev_run_count: u64,
    prev_last_run_at_ms: Option<i64>,
    prev_updated_at_ms: i64,
}

impl HookTimerStore {
    /// Create and atomically persist a new hook timer.
    pub fn create(
        &self,
        req: CreateHookTimerRequest,
        now_ms: i64,
    ) -> Result<HookTimerRecord, HookTimerError> {
        let name = validate_label(&req.name, "name", MAX_HOOK_TIMER_NAME_LEN)?;
        let description = validate_optional_description(req.description)?;
        let command = validate_command(&req.command)?;
        let args = validate_args(req.args)?;
        let working_dir = validate_working_dir(req.working_dir)?;
        validate_env(&req.env)?;
        let env = req.env;
        let timeout_ms = validate_timeout_ms(req.timeout_ms.unwrap_or(DEFAULT_HOOK_TIMER_TIMEOUT_MS))?;
        let status = req.status.unwrap_or(HookTimerStatus::Active);
        validate_requested_status(status)?;
        if let Some(0) = req.max_runs {
            return Err(HookTimerError::InvalidInput(
                "max_runs must be >= 1 when set".into(),
            ));
        }
        let next_run_at_ms = compute_next_run_ms(&req.cadence, now_ms)?;

        self.mutate_and_persist(|staged| {
            if staged.len() >= MAX_HOOK_TIMERS {
                return Err(HookTimerError::CapacityExceeded);
            }
            let id = generate_hook_timer_id(staged)?;
            let record = HookTimerRecord {
                id: id.clone(),
                name,
                description,
                command,
                args,
                working_dir,
                env,
                cadence: req.cadence,
                timeout_ms,
                status,
                max_runs: req.max_runs,
                run_count: 0,
                error_count: 0,
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
                next_run_at_ms: Some(next_run_at_ms),
                last_run_at_ms: None,
                last_status: None,
                last_error: None,
                run_logs: Vec::new(),
            };
            staged.insert(id, record.clone());
            Ok((true, record))
        })
    }

    /// List all stored hook timers in deterministic ID order.
    pub fn list(&self) -> Result<Vec<HookTimerRecord>, HookTimerError> {
        let map = self
            .items
            .lock()
            .map_err(|_| HookTimerError::Io("hook timer lock poisoned".into()))?;
        Ok(map.values().cloned().collect())
    }

    /// Fetch a single hook timer by ID.
    pub fn get(&self, id: &str) -> Result<Option<HookTimerRecord>, HookTimerError> {
        validate_hook_timer_id(id)?;
        let map = self
            .items
            .lock()
            .map_err(|_| HookTimerError::Io("hook timer lock poisoned".into()))?;
        Ok(map.get(id).cloned())
    }

    /// Re-read the persisted file under its sidecar lock, so a delete made by another
    /// daemon sharing this state is seen. A missing file is an error, not a delete: a
    /// queued run was persisted by its claim, and deleting a timer keeps the file.
    pub(super) fn exists_on_disk(&self, id: &str) -> Result<bool, HookTimerError> {
        validate_hook_timer_id(id)?;
        self.mutate_and_persist(|staged| {
            if let Some(path) = &self.path
                && !regular_exists_no_follow(path)?
            {
                return Err(HookTimerError::Io("hook timers file is missing".into()));
            }
            Ok((false, staged.contains_key(id)))
        })
    }

    /// Edit an existing hook timer in place.
    pub fn update(
        &self,
        id: &str,
        patch: UpdateHookTimerRequest,
        now_ms: i64,
    ) -> Result<HookTimerRecord, HookTimerError> {
        validate_hook_timer_id(id)?;
        let UpdateHookTimerRequest {
            name,
            description,
            command,
            args,
            working_dir,
            env,
            cadence,
            timeout_ms,
            max_runs,
            status,
        } = patch;

        if name.is_none()
            && description.is_none()
            && command.is_none()
            && args.is_none()
            && working_dir.is_none()
            && env.is_none()
            && cadence.is_none()
            && timeout_ms.is_none()
            && max_runs.is_none()
            && status.is_none()
        {
            return Err(HookTimerError::InvalidInput("no fields to update".into()));
        }

        let name = name
            .map(|v| validate_label(&v, "name", MAX_HOOK_TIMER_NAME_LEN))
            .transpose()?;
        let description = description
            .map(|v| validate_optional_description(Some(v)))
            .transpose()?;
        let command = command.map(|v| validate_command(&v)).transpose()?;
        let args = args.map(validate_args).transpose()?;
        let working_dir = working_dir
            .map(|v| validate_working_dir(Some(v)))
            .transpose()?;
        if let Some(ref env_map) = env {
            validate_env(env_map)?;
        }
        let timeout_ms = timeout_ms.map(validate_timeout_ms).transpose()?;
        if let Some(st) = status {
            validate_requested_status(st)?;
        }
        let cadence_next_ms = cadence
            .as_ref()
            .map(|c| compute_next_run_ms(c, now_ms))
            .transpose()?;

        self.mutate_and_persist(|staged| {
            let record = staged
                .get_mut(id)
                .ok_or_else(|| HookTimerError::NotFound(id.to_owned()))?;
            let before = record.clone();

            if let Some(v) = name {
                record.name = v;
            }
            if let Some(v) = description {
                record.description = v;
            }
            if let Some(v) = command {
                record.command = v;
            }
            if let Some(v) = args {
                record.args = v;
            }
            if let Some(v) = working_dir {
                record.working_dir = v;
            }
            if let Some(v) = env {
                record.env = v;
            }
            if let Some(v) = timeout_ms {
                record.timeout_ms = v;
            }
            if let Some(v) = max_runs {
                record.max_runs = (v > 0).then_some(v);
            }
            let reactivated = status == Some(HookTimerStatus::Active)
                && record.status != HookTimerStatus::Active;
            if let Some(st) = status {
                record.status = st;
            }
            if let Some(c) = cadence {
                record.cadence = c;
                record.next_run_at_ms = cadence_next_ms;
            } else if reactivated {
                record.next_run_at_ms = Some(compute_next_run_ms(&record.cadence, now_ms)?);
            }

            let changed = *record != before;
            if changed {
                record.updated_at_ms = now_ms;
            }
            Ok((changed, record.clone()))
        })
    }

    /// Delete a hook timer by ID.
    pub fn delete(&self, id: &str) -> Result<HookTimerRecord, HookTimerError> {
        validate_hook_timer_id(id)?;
        self.mutate_and_persist(|staged| {
            let removed = staged
                .remove(id)
                .ok_or_else(|| HookTimerError::NotFound(id.to_owned()))?;
            Ok((true, removed))
        })
    }

    pub(super) fn paused(&self) -> bool {
        self.state_dir().is_some_and(crate::estop::active)
    }

    /// Claim the next due active timer not in `skip`, returning pre-claim metadata so an
    /// ESTOP engaged before execution begins can restore the timer without consuming it.
    pub(super) fn claim_next_due(
        &self,
        now_ms: i64,
        skip: &std::collections::BTreeSet<String>,
    ) -> Result<Option<ClaimedHookTimer>, HookTimerError> {
        if self.paused() {
            return Ok(None);
        }
        self.mutate_and_persist(|staged| {
            for record in staged.values_mut() {
                if skip.contains(&record.id) || record.status != HookTimerStatus::Active {
                    continue;
                }
                let Some(next_at) = record.next_run_at_ms else {
                    continue;
                };
                if next_at > now_ms {
                    continue;
                }
                let prev_status = record.status;
                let prev_next_run_at_ms = record.next_run_at_ms;
                let prev_run_count = record.run_count;
                let prev_last_run_at_ms = record.last_run_at_ms;
                let prev_updated_at_ms = record.updated_at_ms;
                record.run_count = record.run_count.saturating_add(1);
                record.last_run_at_ms = Some(now_ms);
                record.updated_at_ms = now_ms;
                let reached_max = record
                    .max_runs
                    .is_some_and(|max| record.run_count >= max);
                if matches!(record.cadence, HookTimerCadence::Once { .. }) || reached_max {
                    record.status = HookTimerStatus::Completed;
                    record.next_run_at_ms = None;
                } else {
                    record.next_run_at_ms = Some(compute_next_run_ms(&record.cadence, now_ms)?);
                }
                return Ok((
                    true,
                    Some(ClaimedHookTimer {
                        record: record.clone(),
                        run_number: record.run_count,
                        claimed_at_ms: now_ms,
                        prev_status,
                        prev_next_run_at_ms,
                        prev_run_count,
                        prev_last_run_at_ms,
                        prev_updated_at_ms,
                    }),
                ));
            }
            Ok((false, None))
        })
    }

    /// Restore a due timer claimed right before ESTOP engaged so it remains due on resume.
    /// Skips restoration if the state directory vanished or the record changed concurrently.
    pub(super) fn release_unstarted_claim(
        &self,
        claim: &ClaimedHookTimer,
    ) -> Result<(), HookTimerError> {
        if self.state_dir().is_some_and(|dir| !dir.is_dir()) {
            return Ok(());
        }
        self.mutate_and_persist(|staged| {
            let Some(record) = staged.get_mut(&claim.record.id) else {
                return Ok((false, ()));
            };
            if record.run_count != claim.run_number || record.updated_at_ms != claim.claimed_at_ms {
                return Ok((false, ()));
            }
            record.status = claim.prev_status;
            record.next_run_at_ms = claim.prev_next_run_at_ms;
            record.run_count = claim.prev_run_count;
            record.last_run_at_ms = claim.prev_last_run_at_ms;
            record.updated_at_ms = claim.prev_updated_at_ms;
            Ok((true, ()))
        })
    }

    /// Collect all active hook timers whose `next_run_at_ms <= now_ms` and advance their
    /// schedule state atomically before execution begins.
    pub fn claim_due(&self, now_ms: i64) -> Result<Vec<(HookTimerRecord, u64)>, HookTimerError> {
        if self.paused() {
            return Ok(Vec::new());
        }
        self.mutate_and_persist(|staged| {
            let mut due = Vec::new();
            let mut changed = false;
            for record in staged.values_mut() {
                if record.status != HookTimerStatus::Active {
                    continue;
                }
                let Some(next_at) = record.next_run_at_ms else {
                    continue;
                };
                if next_at > now_ms {
                    continue;
                }
                record.run_count = record.run_count.saturating_add(1);
                record.last_run_at_ms = Some(now_ms);
                record.updated_at_ms = now_ms;
                let reached_max = record
                    .max_runs
                    .is_some_and(|max| record.run_count >= max);
                if matches!(record.cadence, HookTimerCadence::Once { .. }) || reached_max {
                    record.status = HookTimerStatus::Completed;
                    record.next_run_at_ms = None;
                } else {
                    record.next_run_at_ms = Some(compute_next_run_ms(&record.cadence, now_ms)?);
                }
                due.push((record.clone(), record.run_count));
                changed = true;
            }
            Ok((changed, due))
        })
    }

    /// Claim a single manual execution for `id`, incrementing `run_count` without altering
    /// `next_run_at_ms` (unless `max_runs` is reached).
    pub fn claim_manual(
        &self,
        id: &str,
        now_ms: i64,
    ) -> Result<(HookTimerRecord, u64), HookTimerError> {
        validate_hook_timer_id(id)?;
        if self.paused() {
            return Err(HookTimerError::Io(crate::estop::BLOCKED.into()));
        }
        self.mutate_and_persist(|staged| {
            let record = staged
                .get_mut(id)
                .ok_or_else(|| HookTimerError::NotFound(id.to_owned()))?;
            record.run_count = record.run_count.saturating_add(1);
            record.last_run_at_ms = Some(now_ms);
            record.updated_at_ms = now_ms;
            if record
                .max_runs
                .is_some_and(|max| record.run_count >= max)
            {
                record.status = HookTimerStatus::Completed;
                record.next_run_at_ms = None;
            }
            let run_number = record.run_count;
            Ok((true, (record.clone(), run_number)))
        })
    }

    /// Append a bounded, secret-redacted execution log entry to `id` and persist atomically.
    pub fn record_run_result(
        &self,
        id: &str,
        run_number: u64,
        result: HookExecutionResult,
    ) -> Result<Option<HookTimerRunLog>, HookTimerError> {
        let (stdout, stdout_redacted_trunc) =
            redact_and_bound_text(&result.stdout, MAX_HOOK_TIMER_OUTPUT_BYTES);
        let (stderr, stderr_redacted_trunc) =
            redact_and_bound_text(&result.stderr, MAX_HOOK_TIMER_OUTPUT_BYTES);
        let error_summary = result
            .error
            .as_deref()
            .map(sanitize_error_summary)
            .filter(|s| !s.is_empty());

        let log_entry = HookTimerRunLog {
            run_id: make_run_id(id, run_number, result.started_at_ms),
            run_number,
            started_at_ms: result.started_at_ms,
            finished_at_ms: result.finished_at_ms,
            duration_ms: result.duration_ms,
            status: result.status,
            exit_code: result.exit_code,
            timed_out: result.timed_out,
            error: error_summary.clone(),
            stdout,
            stderr,
            stdout_truncated: result.stdout_truncated || stdout_redacted_trunc,
            stderr_truncated: result.stderr_truncated || stderr_redacted_trunc,
        };

        self.mutate_and_persist(|staged| {
            let Some(record) = staged.get_mut(id) else {
                // Timer was deleted while the run was in flight.
                return Ok((false, None));
            };
            record.last_status = Some(log_entry.status);
            if log_entry.status.is_error() {
                record.error_count = record.error_count.saturating_add(1);
                record.last_error = error_summary;
            } else {
                record.last_error = None;
            }
            record.updated_at_ms = log_entry.finished_at_ms;
            if record.run_logs.len() >= MAX_HOOK_TIMER_RUN_LOGS {
                let excess = record.run_logs.len() + 1 - MAX_HOOK_TIMER_RUN_LOGS;
                record.run_logs.drain(..excess);
            }
            record.run_logs.push(log_entry.clone());
            Ok((true, Some(log_entry)))
        })
    }

    /// Return run logs for `id`, optionally filtered to errors only and capped to `limit` newest entries.
    pub fn logs(
        &self,
        id: &str,
        errors_only: bool,
        limit: Option<usize>,
    ) -> Result<Vec<HookTimerRunLog>, HookTimerError> {
        validate_hook_timer_id(id)?;
        let map = self
            .items
            .lock()
            .map_err(|_| HookTimerError::Io("hook timer lock poisoned".into()))?;
        let record = map
            .get(id)
            .ok_or_else(|| HookTimerError::NotFound(id.to_owned()))?;
        let mut filtered: Vec<HookTimerRunLog> = record
            .run_logs
            .iter()
            .filter(|entry| !errors_only || entry.status.is_error())
            .cloned()
            .collect();
        if let Some(max) = limit
            && filtered.len() > max
        {
            let drop_count = filtered.len() - max;
            filtered.drain(..drop_count);
        }
        Ok(filtered)
    }
}
