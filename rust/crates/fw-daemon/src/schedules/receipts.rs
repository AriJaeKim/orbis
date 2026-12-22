use super::*;
use crate::execution_journal::{Admission, Ticket, schedule_root};

impl ScheduleStore {
    pub(super) fn reserve_execution(
        &self,
        run: &DueScheduleRun,
    ) -> Result<Option<Ticket>, ScheduleError> {
        let dir = self
            .path
            .as_deref()
            .and_then(std::path::Path::parent)
            .ok_or_else(|| ScheduleError::Io("missing schedule directory".into()))?;
        let builtin = run.schedule_id.starts_with(BUILTIN_LOOP_SCHEDULE_PREFIX);
        let root = schedule_root(&run.occurrence_id);
        match Ticket::begin_submitted(
            dir,
            "occurrence",
            &run.occurrence_id,
            run,
            &root,
            builtin.then_some(&run.schedule_id),
        )? {
            Admission::New(t) => Ok(Some(t)),
            Admission::Replay(_) => Ok(None),
            Admission::Busy => Err(ScheduleError::Backlogged),
            Admission::Conflict => Err(ScheduleError::RequestConflict),
        }
    }
}

pub(super) fn settle(
    ticket: Ticket,
    result: &std::thread::Result<Result<String, String>>,
    mode: ExecutionMode,
    withheld: bool,
) -> std::io::Result<()> {
    match result {
        // The monitor stopped the run before anything was submitted.
        _ if withheld => ticket.release(),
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
