//! Admission gate for new work.
//!
//! While a restart drains, the gate refuses work that has not started. Work already
//! accepted keeps its permit, and callbacks that finish running work are never refused.
#![forbid(unsafe_code)]

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

/// What a permit is held for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum WorkKind {
    Prompt,
    Harness,
    Delegate,
    Dispatch,
    Script,
    Schedule,
    HookTimer,
    FeatureRequest,
    Coach,
    Refill,
    Watch,
    Mailbox,
    /// Any other request that starts a job, such as a check, a rebuild or a probe.
    Job,
    /// A request that completes running work, such as an approval or a message.
    Callback,
}

/// The gate refused new work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Draining {
    /// Time until the drain deadline; zero once the restart is committed.
    pub remaining_ms: u64,
}

#[derive(Debug, Default)]
struct State {
    closed_until: Option<Instant>,
    /// Set once, when the process is certain to exit for a restart.
    interrupted: bool,
    held: BTreeMap<WorkKind, usize>,
}

/// Cheap to clone; every clone shares one gate. `Default` is an open gate.
#[derive(Debug, Clone, Default)]
pub struct AdmissionGate(Arc<Mutex<State>>);

/// Held while the admitted work runs.
#[derive(Debug)]
pub struct Permit {
    gate: AdmissionGate,
    kind: WorkKind,
}

impl Clone for Permit {
    /// Counts the same admitted work once more, for a thread that carries part of it. Works
    /// on a closed gate.
    fn clone(&self) -> Self {
        self.gate.enter_accepted(self.kind)
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        let mut state = self.gate.state();
        if let Some(held) = state.held.get_mut(&self.kind) {
            *held = held.saturating_sub(1);
        }
    }
}

impl AdmissionGate {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn grant(&self, state: &mut State, kind: WorkKind) -> Permit {
        *state.held.entry(kind).or_default() += 1;
        Permit {
            gate: self.clone(),
            kind,
        }
    }

    /// Admits new work, or reports the drain. The check and the count share one lock,
    /// so a census taken after [`Self::close`] sees every admitted permit.
    pub fn try_enter(&self, kind: WorkKind) -> Result<Permit, Draining> {
        let mut state = self.state();
        match state.closed_until {
            Some(until) => Err(Draining {
                remaining_ms: millis(until.saturating_duration_since(Instant::now())),
            }),
            None => Ok(self.grant(&mut state, kind)),
        }
    }

    /// Counts work that was accepted before the drain, or a callback that ends it.
    /// Never refused.
    pub fn enter_accepted(&self, kind: WorkKind) -> Permit {
        let mut state = self.state();
        self.grant(&mut state, kind)
    }

    pub fn is_open(&self) -> bool {
        self.state().closed_until.is_none()
    }

    /// A tick's permit does not authorize new claims once draining starts.
    pub(crate) fn allows_refill(&self) -> bool {
        let state = self.state();
        state.closed_until.is_none() && !state.interrupted
    }

    pub(crate) fn close(&self, remaining: Duration) {
        self.state().closed_until = Some(Instant::now() + remaining);
    }

    pub(crate) fn reopen(&self) {
        self.state().closed_until = None;
    }

    /// Tells the threads that run admitted work to end it. Never undone.
    pub(crate) fn interrupt(&self) {
        self.state().interrupted = true;
    }

    pub(crate) fn is_interrupted(&self) -> bool {
        self.state().interrupted
    }

    /// Permits held for `kind`.
    pub(crate) fn held(&self, kind: WorkKind) -> usize {
        self.state().held.get(&kind).copied().unwrap_or(0)
    }

    /// Permits held for everything except callbacks and mailbox sends, which the
    /// census reports on their own.
    pub(crate) fn held_work(&self) -> usize {
        self.state()
            .held
            .iter()
            .filter(|(kind, _)| !matches!(kind, WorkKind::Callback | WorkKind::Mailbox))
            .map(|(_, count)| count)
            .sum()
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_gate_refuses_new_work_and_keeps_accepted_work_counted() {
        let gate = AdmissionGate::default();
        let running = gate.try_enter(WorkKind::Prompt).unwrap();
        gate.close(Duration::from_secs(10));
        // A clone shares the closed state.
        let clone = || gate.clone();
        let refused = clone().try_enter(WorkKind::Delegate).unwrap_err();
        assert!((9_000..=10_000).contains(&refused.remaining_ms));
        assert_eq!(gate.held(WorkKind::Delegate), 0);
        let accepted = gate.enter_accepted(WorkKind::HookTimer);
        let callback = gate.enter_accepted(WorkKind::Callback);
        let send = gate.enter_accepted(WorkKind::Mailbox);
        assert_eq!(gate.held_work(), 2);
        assert_eq!(gate.held(WorkKind::Callback), 1);
        assert_eq!(gate.held(WorkKind::Mailbox), 1);
        drop((running, accepted, callback, send));
        assert_eq!(gate.held_work(), 0);
        gate.reopen();
        assert!(gate.is_open() && gate.try_enter(WorkKind::Delegate).is_ok());
    }

    #[test]
    fn a_cloned_permit_is_counted_until_it_is_dropped() {
        let gate = AdmissionGate::default();
        let permit = gate.try_enter(WorkKind::Watch).unwrap();
        gate.close(Duration::ZERO);
        let in_thread = permit.clone();
        drop(permit);
        assert_eq!(gate.held(WorkKind::Watch), 1);
        drop(in_thread);
        assert_eq!(gate.held_work(), 0);
    }

    #[test]
    fn an_expired_deadline_still_refuses_until_reopened() {
        let gate = AdmissionGate::default();
        gate.close(Duration::ZERO);
        assert_eq!(
            gate.try_enter(WorkKind::Script).unwrap_err(),
            Draining { remaining_ms: 0 }
        );
    }
}
