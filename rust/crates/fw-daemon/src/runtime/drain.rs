//! The restart drain state machine: serving, draining, cutover, stopping.
//!
//! Pure: the caller supplies the event, the latest census and a monotonic clock, then
//! performs the returned action. `restart.rs` owns the clock and the I/O.
#![forbid(unsafe_code)]

use super::idle_census::Census;
use serde::{Deserialize, Serialize};

pub const DRAIN_DEADLINE_DEFAULT_S: u64 = 120;
pub const DRAIN_DEADLINE_MIN_S: u64 = 10;
pub const DRAIN_DEADLINE_MAX_S: u64 = 1800;
/// How long every census reading must stay at zero before the daemon counts as idle.
pub const IDLE_CONFIRM_MS: u64 = 500;
pub const CENSUS_INTERVAL_MS: u64 = 250;
/// How long cutover waits for callbacks that are still being answered.
pub const STOP_CALLBACK_GRACE_MS: u64 = 2_000;

/// What happens when work is still running at the deadline.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnDeadline {
    /// Give up on this restart and accept new work again.
    #[default]
    Reopen,
    /// Restart anyway, which interrupts the running work.
    Restart,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Tick,
    Begin {
        request_id: String,
        deadline_s: u64,
        on_deadline: OnDeadline,
    },
    Cancel {
        request_id: String,
    },
    Force {
        request_id: String,
    },
    /// The relaunch helper is running and waits for this process to exit.
    RelaunchReady,
    RelaunchFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejection {
    AlreadyDraining,
    NotDraining,
    RequestMismatch,
    /// The restart is committed and can no longer change.
    TooLate,
    InvalidDeadline,
}

/// Why admission reopened without a restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reopened {
    Cancelled,
    DeadlineReached,
    RelaunchUnavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    None,
    CloseAdmission,
    ReopenAdmission(Reopened),
    /// Record the restart intent and start the relaunch helper, then report
    /// [`Event::RelaunchReady`] or [`Event::RelaunchFailed`].
    PrepareRelaunch,
    /// Leave the daemon loop with the restart exit code.
    Stop,
    Reject(Rejection),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    #[default]
    Serving,
    Draining,
    Cutover,
    Stopping,
}

#[derive(Debug, Default)]
enum Phase {
    #[default]
    Serving,
    Draining {
        idle_since: Option<u64>,
    },
    Cutover {
        ready_at: Option<u64>,
    },
    Stopping,
}

#[derive(Debug, Clone)]
pub struct Request {
    pub id: String,
    pub deadline_ms: u64,
    pub on_deadline: OnDeadline,
}

#[derive(Debug, Default)]
pub struct Drain {
    phase: Phase,
    request: Option<Request>,
}

impl Drain {
    pub fn state(&self) -> State {
        match self.phase {
            Phase::Serving => State::Serving,
            Phase::Draining { .. } => State::Draining,
            Phase::Cutover { .. } => State::Cutover,
            Phase::Stopping => State::Stopping,
        }
    }

    /// The restart in progress, or `None` while serving.
    pub fn request(&self) -> Option<&Request> {
        self.request.as_ref()
    }

    pub fn step(&mut self, event: Event, census: &Census, now: u64) -> Action {
        match event {
            Event::Begin {
                request_id,
                deadline_s,
                on_deadline,
            } => self.begin(request_id, deadline_s, on_deadline, now),
            Event::Cancel { request_id } => match self.check(&request_id) {
                Some(rejection) => Action::Reject(rejection),
                None => self.reopen(Reopened::Cancelled),
            },
            Event::Force { request_id } => match self.check(&request_id) {
                Some(rejection) => Action::Reject(rejection),
                None => self.cut_over(),
            },
            Event::RelaunchReady => {
                if let Phase::Cutover { ready_at } = &mut self.phase {
                    ready_at.get_or_insert(now);
                }
                Action::None
            }
            Event::RelaunchFailed => match self.phase {
                Phase::Cutover { ready_at: None } => self.reopen(Reopened::RelaunchUnavailable),
                _ => Action::None,
            },
            Event::Tick => self.tick(census, now),
        }
    }

    fn begin(&mut self, id: String, deadline_s: u64, on_deadline: OnDeadline, now: u64) -> Action {
        if !matches!(self.phase, Phase::Serving) {
            return Action::Reject(Rejection::AlreadyDraining);
        }
        if !(DRAIN_DEADLINE_MIN_S..=DRAIN_DEADLINE_MAX_S).contains(&deadline_s) {
            return Action::Reject(Rejection::InvalidDeadline);
        }
        self.phase = Phase::Draining { idle_since: None };
        self.request = Some(Request {
            id,
            deadline_ms: now + deadline_s * 1000,
            on_deadline,
        });
        Action::CloseAdmission
    }

    /// Why `id` cannot change the current drain, if it cannot.
    fn check(&self, id: &str) -> Option<Rejection> {
        match self.phase {
            Phase::Serving => Some(Rejection::NotDraining),
            _ if self.request.as_ref().is_none_or(|request| request.id != id) => {
                Some(Rejection::RequestMismatch)
            }
            Phase::Draining { .. } => None,
            Phase::Cutover { .. } | Phase::Stopping => Some(Rejection::TooLate),
        }
    }

    fn reopen(&mut self, reason: Reopened) -> Action {
        *self = Self::default();
        Action::ReopenAdmission(reason)
    }

    fn cut_over(&mut self) -> Action {
        self.phase = Phase::Cutover { ready_at: None };
        Action::PrepareRelaunch
    }

    fn tick(&mut self, census: &Census, now: u64) -> Action {
        match &mut self.phase {
            Phase::Serving | Phase::Stopping => Action::None,
            Phase::Draining { idle_since } => {
                if census.is_idle() {
                    let since = *idle_since.get_or_insert(now);
                    if now.saturating_sub(since) >= IDLE_CONFIRM_MS {
                        return self.cut_over();
                    }
                } else {
                    *idle_since = None;
                }
                match &self.request {
                    Some(request) if now >= request.deadline_ms => match request.on_deadline {
                        OnDeadline::Reopen => self.reopen(Reopened::DeadlineReached),
                        OnDeadline::Restart => self.cut_over(),
                    },
                    _ => Action::None,
                }
            }
            // A forced cutover starts on an HTTP thread; the daemon loop picks it up here.
            Phase::Cutover { ready_at: None } => Action::PrepareRelaunch,
            Phase::Cutover {
                ready_at: Some(since),
            } => {
                let waited = now.saturating_sub(*since) >= STOP_CALLBACK_GRACE_MS;
                if census.callbacks == Some(0) || waited {
                    self.phase = Phase::Stopping;
                    Action::Stop
                } else {
                    Action::None
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn begin(on_deadline: OnDeadline) -> Drain {
        let mut drain = Drain::default();
        let event = Event::Begin {
            request_id: "r1".into(),
            deadline_s: DRAIN_DEADLINE_MIN_S,
            on_deadline,
        };
        assert_eq!(
            drain.step(event, &Census::default(), 1_000),
            Action::CloseAdmission
        );
        assert_eq!(drain.state(), State::Draining);
        drain
    }

    fn tick(drain: &mut Drain, census: &Census, now: u64) -> Action {
        drain.step(Event::Tick, census, now)
    }

    fn busy() -> Census {
        Census {
            delegates: Some(1),
            ..Census::idle()
        }
    }

    #[test]
    fn idle_needs_two_zero_readings_half_a_second_apart() {
        let mut drain = begin(OnDeadline::Reopen);
        let idle = Census::idle();
        assert_eq!(tick(&mut drain, &idle, 1_250), Action::None);
        assert_eq!(tick(&mut drain, &idle, 1_500), Action::None);
        // Work seen between two idle readings starts the confirmation again.
        assert_eq!(tick(&mut drain, &busy(), 1_700), Action::None);
        assert_eq!(tick(&mut drain, &idle, 1_800), Action::None);
        assert_eq!(tick(&mut drain, &idle, 2_299), Action::None);
        assert_eq!(tick(&mut drain, &idle, 2_300), Action::PrepareRelaunch);
        assert_eq!(drain.state(), State::Cutover);
    }

    #[test]
    fn an_unknown_count_never_becomes_idle() {
        let mut drain = begin(OnDeadline::Reopen);
        let unknown = Census {
            journal_workers: None,
            ..Census::idle()
        };
        for now in (1_000..11_000).step_by(250) {
            assert_eq!(tick(&mut drain, &unknown, now), Action::None);
        }
        assert_eq!(
            tick(&mut drain, &unknown, 11_000),
            Action::ReopenAdmission(Reopened::DeadlineReached)
        );
        assert_eq!(drain.state(), State::Serving);
        assert!(drain.request().is_none());
    }

    #[test]
    fn restart_on_deadline_cuts_over_with_work_running() {
        let mut drain = begin(OnDeadline::Restart);
        assert_eq!(tick(&mut drain, &busy(), 10_999), Action::None);
        assert_eq!(tick(&mut drain, &busy(), 11_000), Action::PrepareRelaunch);
    }

    #[test]
    fn stop_waits_for_the_helper_and_then_for_callbacks() {
        let mut drain = begin(OnDeadline::Reopen);
        let force = Event::Force {
            request_id: "r1".into(),
        };
        assert_eq!(
            drain.step(force, &busy(), 1_100),
            Action::PrepareRelaunch
        );
        assert_eq!(tick(&mut drain, &busy(), 1_200), Action::PrepareRelaunch);
        let answering = Census {
            callbacks: Some(1),
            ..busy()
        };
        drain.step(Event::RelaunchReady, &answering, 1_300);
        assert_eq!(tick(&mut drain, &answering, 3_299), Action::None);
        assert_eq!(tick(&mut drain, &answering, 3_300), Action::Stop);
        assert_eq!(drain.state(), State::Stopping);
        assert_eq!(tick(&mut drain, &answering, 9_000), Action::None);

        let mut drain = begin(OnDeadline::Restart);
        tick(&mut drain, &busy(), 11_000);
        drain.step(Event::RelaunchReady, &busy(), 11_001);
        assert_eq!(tick(&mut drain, &busy(), 11_002), Action::Stop);
    }

    #[test]
    fn a_failed_helper_reopens_admission() {
        let mut drain = begin(OnDeadline::Restart);
        tick(&mut drain, &busy(), 11_000);
        assert_eq!(
            drain.step(Event::RelaunchFailed, &busy(), 11_001),
            Action::ReopenAdmission(Reopened::RelaunchUnavailable)
        );
        assert_eq!(drain.state(), State::Serving);
    }

    #[test]
    fn control_requests_are_checked_against_the_running_drain() {
        let none = Census::default();
        let cancel = |id: &str| Event::Cancel {
            request_id: id.into(),
        };
        let start = |deadline_s| Event::Begin {
            request_id: "r2".into(),
            deadline_s,
            on_deadline: OnDeadline::Reopen,
        };
        let mut drain = Drain::default();
        let reject = Action::Reject;
        assert_eq!(drain.step(cancel("r1"), &none, 0), reject(Rejection::NotDraining));
        for bad in [0, DRAIN_DEADLINE_MIN_S - 1, DRAIN_DEADLINE_MAX_S + 1, u64::MAX] {
            assert_eq!(drain.step(start(bad), &none, 0), reject(Rejection::InvalidDeadline));
        }
        let mut drain = begin(OnDeadline::Reopen);
        assert_eq!(drain.step(start(60), &none, 0), reject(Rejection::AlreadyDraining));
        assert_eq!(drain.step(cancel("zz"), &none, 0), reject(Rejection::RequestMismatch));
        assert_eq!(
            drain.step(cancel("r1"), &none, 0),
            Action::ReopenAdmission(Reopened::Cancelled)
        );
        let mut drain = begin(OnDeadline::Reopen);
        drain.step(Event::Force { request_id: "r1".into() }, &none, 0);
        assert_eq!(drain.step(cancel("r1"), &none, 0), reject(Rejection::TooLate));
    }
}
