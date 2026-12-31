//! One reading of every kind of running work, used to decide when a drain is idle.
#![forbid(unsafe_code)]

use super::admission::{AdmissionGate, WorkKind};
use serde::Serialize;

/// `None` is unknown: it blocks idle and is never reported as zero.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Census {
    pub admission_permits: Option<usize>,
    pub prompts: Option<usize>,
    pub delegates: Option<usize>,
    pub harness_runs: Option<usize>,
    pub scripts: Option<usize>,
    pub journal_workers: Option<usize>,
    pub mailbox_sends: Option<usize>,
    pub callbacks: Option<usize>,
}

impl Census {
    /// Starts a reading with the counts the gate owns; the rest stays unknown.
    pub(crate) fn from_gate(gate: &AdmissionGate) -> Self {
        Self {
            admission_permits: Some(gate.held_work()),
            mailbox_sends: Some(gate.held(WorkKind::Mailbox)),
            callbacks: Some(gate.held(WorkKind::Callback)),
            ..Self::default()
        }
    }

    fn counts(&self) -> [Option<usize>; 8] {
        let Self {
            admission_permits,
            prompts,
            delegates,
            harness_runs,
            scripts,
            journal_workers,
            mailbox_sends,
            callbacks,
        } = *self;
        [
            admission_permits,
            prompts,
            delegates,
            harness_runs,
            scripts,
            journal_workers,
            mailbox_sends,
            callbacks,
        ]
    }

    /// Every count is known and zero.
    pub fn is_idle(&self) -> bool {
        self.counts().iter().all(|count| *count == Some(0))
    }

    #[cfg(test)]
    pub(crate) fn idle() -> Self {
        Self {
            prompts: Some(0),
            delegates: Some(0),
            harness_runs: Some(0),
            scripts: Some(0),
            journal_workers: Some(0),
            ..Self::from_gate(&AdmissionGate::default())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_running_or_unknown_count_blocks_idle() {
        assert!(Census::idle().is_idle());
        assert!(!Census::default().is_idle());
        type Field = fn(&mut Census) -> &mut Option<usize>;
        let fields: [Field; 8] = [
            |c| &mut c.admission_permits,
            |c| &mut c.prompts,
            |c| &mut c.delegates,
            |c| &mut c.harness_runs,
            |c| &mut c.scripts,
            |c| &mut c.journal_workers,
            |c| &mut c.mailbox_sends,
            |c| &mut c.callbacks,
        ];
        for field in fields {
            for value in [None, Some(1)] {
                let mut census = Census::idle();
                *field(&mut census) = value;
                assert!(!census.is_idle(), "{census:?}");
            }
        }
    }

    #[test]
    fn unknown_serializes_as_null() {
        let value = serde_json::to_value(Census::default()).unwrap();
        assert!(value["delegates"].is_null());
    }

    #[test]
    fn gate_counts_are_split_by_field() {
        let gate = AdmissionGate::default();
        let _work = gate.enter_accepted(WorkKind::Script);
        let _send = gate.enter_accepted(WorkKind::Mailbox);
        let census = Census::from_gate(&gate);
        assert_eq!(census.admission_permits, Some(1));
        assert_eq!(census.mailbox_sends, Some(1));
        assert_eq!(census.callbacks, Some(0));
        assert_eq!(census.prompts, None);
    }
}
