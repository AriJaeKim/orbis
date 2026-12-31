//! Dispatcher double shared by the monitor, retry ladder and notepad tests.
use super::*;
use std::collections::VecDeque;

/// Far in the future, so receipts are stamped with the logical tick time.
pub(super) const NOW_MS: i64 = 4_000_000_000_000;
pub(super) const SIX_HOURS_SECS: u64 = 6 * 60 * 60;
pub(super) const SIX_HOURS_MS: i64 = SIX_HOURS_SECS as i64 * 1_000;

/// Replays scripted results, then succeeds, and keeps every prompt it was given.
#[derive(Default)]
pub(super) struct Observed {
    script: Mutex<VecDeque<ObservedDispatch>>,
    prompts: Mutex<Vec<String>>,
}

impl Observed {
    pub(super) fn then(&self, result: Result<&str, &str>, tool_calls_attempted: Option<u64>) {
        self.script.lock().unwrap().push_back(ObservedDispatch {
            result: result.map(Into::into).map_err(Into::into),
            tool_calls_attempted,
            submission: Submission::Unknown,
        });
    }

    pub(super) fn prompts(&self) -> Vec<String> {
        self.prompts.lock().unwrap().clone()
    }

    pub(super) fn launches(&self) -> usize {
        self.prompts.lock().unwrap().len()
    }
}

impl ScheduleDispatcher for Observed {
    fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
        self.dispatch_observed(run).result
    }

    fn dispatch_observed(&self, run: &DueScheduleRun) -> ObservedDispatch {
        self.prompts.lock().unwrap().push(run.prompt.clone());
        let next = self.script.lock().unwrap().pop_front();
        next.unwrap_or(ObservedDispatch {
            result: Ok("ok".into()),
            tool_calls_attempted: Some(1),
            submission: Submission::Unknown,
        })
    }
}

pub(super) fn service(store: ScheduleStore) -> (ScheduleService, Arc<Observed>) {
    let dispatcher = Arc::new(Observed::default());
    (
        ScheduleService::new(store, Box::new(Arc::clone(&dispatcher))),
        dispatcher,
    )
}

pub(super) fn record(service: &ScheduleService, id: &str) -> ScheduleRecord {
    service.store().get(id).unwrap().unwrap()
}
