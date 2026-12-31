//! Connects the drain state machine to the clock, the admission gate and the relaunch helper.
//!
//! HTTP handlers and the daemon loop share one [`RestartControl`]. Handlers only step the
//! machine; the loop owns the census, the helper and the exit.
#![forbid(unsafe_code)]

use super::{
    admission::AdmissionGate,
    drain::{Action, CENSUS_INTERVAL_MS, Drain, Event, Rejection, Reopened, State},
    idle_census::Census,
};
use crate::service::relaunch;
use serde_json::{Value, json};
use std::{
    io,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, OnceLock, PoisonError},
    time::{Duration, Instant},
};

/// How to start the replacement process.
#[derive(Debug, Clone)]
pub struct RelaunchPlan {
    /// Resolved at startup: an update can rename the running executable.
    pub runner: PathBuf,
    pub staging: bool,
}

#[derive(Debug)]
pub(crate) enum ControlError {
    /// This process cannot be replaced; [`RestartControl::view`] carries the reason.
    Unsupported,
    Rejected(Rejection),
}

#[derive(Debug, Default)]
struct Inner {
    drain: Drain,
    /// The latest reading, reset to unknown when a drain begins.
    census: Census,
    last_outcome: Option<Reopened>,
    next_tick_ms: u64,
}

#[derive(Debug)]
pub(crate) struct RestartControl {
    gate: AdmissionGate,
    origin: Instant,
    inner: Mutex<Inner>,
    plan: OnceLock<Result<RelaunchPlan, &'static str>>,
}

impl Default for RestartControl {
    fn default() -> Self {
        Self {
            gate: AdmissionGate::default(),
            origin: Instant::now(),
            inner: Mutex::default(),
            plan: OnceLock::new(),
        }
    }
}

impl RestartControl {
    pub(crate) fn gate(&self) -> &AdmissionGate {
        &self.gate
    }

    /// Called once by the daemon loop with the plan, or why there is none.
    pub(crate) fn arm(&self, plan: Result<RelaunchPlan, &'static str>) {
        let _ = self.plan.set(plan);
    }

    fn plan(&self) -> Result<&RelaunchPlan, &'static str> {
        match self.plan.get() {
            Some(Ok(plan)) => Ok(plan),
            Some(Err(reason)) => Err(reason),
            None => Err("daemon_loop_not_running"),
        }
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.origin.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Steps the machine and moves the gate under one lock, so the two never disagree.
    fn step(&self, inner: &mut Inner, event: Event) -> Action {
        let now = self.now_ms();
        let action = inner.drain.step(event, &inner.census, now);
        match action {
            Action::CloseAdmission => {
                inner.census = Census::default();
                inner.last_outcome = None;
                inner.next_tick_ms = now;
                let deadline = inner.drain.request().map_or(now, |r| r.deadline_ms);
                self.gate
                    .close(Duration::from_millis(deadline.saturating_sub(now)));
            }
            Action::ReopenAdmission(reason) => {
                inner.last_outcome = Some(reason);
                self.gate.reopen();
            }
            Action::PrepareRelaunch => {
                // The restart is certain now, so clients get no remaining drain time.
                self.gate.close(Duration::ZERO);
                inner.next_tick_ms = now;
            }
            _ => {}
        }
        action
    }

    /// Applies a begin, cancel or force request from the API.
    pub(crate) fn request(&self, event: Event) -> Result<(), ControlError> {
        self.plan().map_err(|_| ControlError::Unsupported)?;
        match self.step(&mut self.inner(), event) {
            Action::Reject(rejection) => Err(ControlError::Rejected(rejection)),
            _ => Ok(()),
        }
    }

    /// Runs one drain tick when due. Returns true when the daemon loop must exit so the
    /// helper can start the replacement.
    pub(super) fn poll(&self, dir: &Path, census: impl FnOnce() -> Census) -> bool {
        self.poll_with(census, |id, plan| relaunch::prepare(dir, id, plan))
    }

    fn poll_with(
        &self,
        census: impl FnOnce() -> Census,
        prepare: impl FnOnce(&str, &RelaunchPlan) -> io::Result<()>,
    ) -> bool {
        let request_id = {
            let mut inner = self.inner();
            let now = self.now_ms();
            if inner.drain.state() == State::Serving || now < inner.next_tick_ms {
                return false;
            }
            inner.next_tick_ms = now + CENSUS_INTERVAL_MS;
            inner.drain.request().map(|request| request.id.clone())
        };
        // Taken without the lock: a reading can open the journal database.
        let reading = census();
        let mut inner = self.inner();
        // The drain was cancelled, or replaced by a newer request, during the reading.
        if inner.drain.state() == State::Serving
            || inner.drain.request().map(|request| &request.id) != request_id.as_ref()
        {
            return false;
        }
        inner.census = reading;
        match self.step(&mut inner, Event::Tick) {
            Action::Stop => true,
            Action::PrepareRelaunch => {
                let id = inner.drain.request().map(|request| request.id.clone());
                // Cancel is already refused in cutover, so the lock is not needed here.
                drop(inner);
                let prepared = match (id, self.plan()) {
                    (Some(id), Ok(plan)) => prepare(&id, plan),
                    _ => Err(io::ErrorKind::Unsupported.into()),
                };
                let event = match prepared {
                    Ok(()) => Event::RelaunchReady,
                    Err(error) => {
                        eprintln!("fw-daemon: restart abandoned: {error}");
                        Event::RelaunchFailed
                    }
                };
                self.step(&mut self.inner(), event);
                false
            }
            _ => false,
        }
    }

    /// The `restart` object of `GET /v1/updater/status`.
    pub(crate) fn view(&self, dir: Option<&Path>) -> Value {
        let unsupported = self.plan().err();
        let inner = self.inner();
        let state = inner.drain.state();
        let request = inner.drain.request();
        let now = self.now_ms();
        let committed = matches!(state, State::Cutover | State::Stopping);
        let remaining_ms = request.map(|r| match committed {
            true => 0,
            false => r.deadline_ms.saturating_sub(now),
        });
        json!({
            "supported": unsupported.is_none(),
            "unsupported_reason": unsupported,
            "state": state,
            "request_id": request.map(|r| &r.id),
            "remaining_ms": remaining_ms,
            "on_deadline": request.map(|r| r.on_deadline),
            "census": (state != State::Serving).then_some(inner.census),
            "last_outcome": inner.last_outcome,
            "last_restart": dir.and_then(relaunch::last_restart),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::{admission::WorkKind, drain::OnDeadline};
    use super::*;

    fn armed() -> RestartControl {
        let control = RestartControl::default();
        control.arm(Ok(RelaunchPlan {
            runner: "fw-daemon".into(),
            staging: false,
        }));
        control
    }

    fn begin() -> Event {
        Event::Begin {
            request_id: "r1".into(),
            deadline_s: 60,
            on_deadline: OnDeadline::Reopen,
        }
    }

    fn force(control: &RestartControl) {
        control
            .request(Event::Force {
                request_id: "r1".into(),
            })
            .unwrap();
        control.inner().next_tick_ms = 0;
    }

    #[test]
    fn requests_need_an_armed_daemon_loop() {
        let control = RestartControl::default();
        assert!(matches!(
            control.request(begin()),
            Err(ControlError::Unsupported)
        ));
        assert!(control.gate().is_open());
        control.arm(Err("run_overrides"));
        assert_eq!(control.view(None)["unsupported_reason"], "run_overrides");
    }

    #[test]
    fn begin_closes_the_gate_and_cancel_reopens_it() {
        let control = armed();
        control.request(begin()).unwrap();
        let refused = control.gate().try_enter(WorkKind::Prompt).unwrap_err();
        assert!((59_000..=60_000).contains(&refused.remaining_ms));
        let view = control.view(None);
        assert_eq!(view["state"], "draining");
        assert_eq!(view["request_id"], "r1");
        assert!(view["census"]["delegates"].is_null());
        control
            .request(Event::Cancel {
                request_id: "r1".into(),
            })
            .unwrap();
        assert!(control.gate().is_open());
        let view = control.view(None);
        assert_eq!(view["last_outcome"], "cancelled");
        assert!(view["census"].is_null() && view["remaining_ms"].is_null());
    }

    #[test]
    fn a_ready_helper_stops_the_loop_and_a_failed_one_reopens_the_gate() {
        let control = armed();
        control.request(begin()).unwrap();
        force(&control);
        assert!(!control.poll_with(Census::idle, |id, _| {
            assert_eq!(id, "r1");
            Ok(())
        }));
        assert_eq!(control.view(None)["remaining_ms"], 0);
        let refused = control.gate().try_enter(WorkKind::Prompt).unwrap_err();
        assert_eq!(refused.remaining_ms, 0);
        // The next tick is due at once.
        assert!(control.poll_with(Census::idle, |_, _| unreachable!("prepared once")));
        let view = control.view(None);
        assert_eq!((&view["state"], &view["remaining_ms"]), (&json!("stopping"), &json!(0)));
        assert!(!control.gate().is_open());

        let control = armed();
        control.request(begin()).unwrap();
        force(&control);
        assert!(!control.poll_with(Census::idle, |_, _| Err(io::Error::other("no helper"))));
        assert!(control.gate().is_open());
        assert_eq!(control.view(None)["last_outcome"], "relaunch_unavailable");
    }

    #[test]
    fn a_reading_of_an_older_request_is_discarded() {
        let cancel = |control: &RestartControl| {
            let request_id = "r1".into();
            control.request(Event::Cancel { request_id }).unwrap();
        };
        let control = armed();
        control.request(begin()).unwrap();
        let reading = || {
            cancel(&control);
            Census::idle()
        };
        assert!(!control.poll_with(reading, |_, _| panic!("cancelled")));
        assert_eq!(control.view(None)["state"], "serving");

        control.request(begin()).unwrap();
        let reading = || {
            cancel(&control);
            let (deadline_s, on_deadline) = (60, OnDeadline::Reopen);
            let request_id = "r2".into();
            control.request(Event::Begin { request_id, deadline_s, on_deadline }).unwrap();
            Census::idle()
        };
        assert!(!control.poll_with(reading, |_, _| panic!("replaced")));
        let view = control.view(None);
        assert_eq!(view["request_id"], "r2");
        assert!(view["census"]["delegates"].is_null(), "the old reading was kept");
    }
}
