use super::*;
use crate::execution_journal::{Admission, Ticket, schedule_root};

impl ScheduleStore {
    pub(super) fn reserve_execution(
        &self,
        run: &DueScheduleRun,
    ) -> Result<Option<Ticket>, ScheduleError> {
        let dir = self
            .state_dir()
            .ok_or_else(|| ScheduleError::Io("missing schedule directory".into()))?;
        let builtin = run.schedule_id.starts_with(BUILTIN_LOOP_SCHEDULE_PREFIX);
        let root = schedule_root(&run.occurrence_id);
        // The journal compares both the token and the payload. A host-local
        // counter must not turn a retry of the same fleet slot into a conflict.
        let mut normalized;
        let run = if run.occurrence_id.starts_with("fleet_once:") {
            normalized = run.clone();
            normalized.run_number = 0;
            &normalized
        } else {
            run
        };
        self.check_writer(self.snapshot(true)?.max_fence_epoch)?;
        match Ticket::begin_submitted(
            dir,
            "occurrence",
            &run.occurrence_id,
            run,
            &root,
            builtin.then_some(&run.schedule_id),
        )? {
            // A settled receipt can be pruned, so the run history must agree.
            Admission::New(ticket) if !builtin => {
                match self.settled(&run.schedule_id, &run.occurrence_id) {
                    Ok(false) => Ok(Some(ticket)),
                    Ok(true) => {
                        ticket.release()?;
                        Ok(None)
                    }
                    Err(err) => {
                        ticket.release()?;
                        Err(err)
                    }
                }
            }
            Admission::New(ticket) => Ok(Some(ticket)),
            Admission::Replay(_) => Ok(None),
            Admission::Busy => Err(ScheduleError::Backlogged),
            Admission::Conflict => Err(ScheduleError::RequestConflict),
        }
    }

    /// The stored history already ended this occurrence, or evicted it.
    fn settled(&self, schedule_id: &str, occurrence_id: &str) -> Result<bool, ScheduleError> {
        let snapshot = self.snapshot(true)?;
        let Some(record) = snapshot.records.get(schedule_id) else {
            return Ok(false);
        };
        Ok(
            match record
                .run_history
                .iter()
                .find(|entry| entry.occurrence_id == occurrence_id)
            {
                Some(entry) => entry.status != OccurrenceStatus::Pending,
                None => {
                    occurrence::classify_unbound_occurrence(record, occurrence_id)
                        == OccurrenceOutcomeDisposition::Stale
                }
            },
        )
    }
}

pub(super) fn settle(
    ticket: Ticket,
    result: &std::thread::Result<Result<String, String>>,
    mode: ExecutionMode,
    not_submitted: bool,
) -> std::io::Result<()> {
    match result {
        // The run stopped before anything was submitted.
        _ if not_submitted => ticket.release(),
        Ok(Ok(_)) => ticket.confirm(200),
        Ok(Err(reason))
            if is_deferrable_admission(mode, reason)
                || reason == schedule_output::admission_timeout(mode) =>
        {
            ticket.release()
        }
        _ => ticket.unknown(),
    }
}
