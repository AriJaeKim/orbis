//! Dispatch mode limits: an administrator `max_runtime_mode` ceiling and the
//! rule that a delegated child can never exceed its parent's modes.
//!
//! Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.)
//! (`apps/server/src/orchestration-v2/DispatchModeLimit.ts`).
#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

/// Rank of the most restrictive runtime mode.
const RANK_APPROVAL_REQUIRED: u8 = 0;
const RANK_AUTO_ACCEPT_EDITS: u8 = 1;
const RANK_AUTO: u8 = 2;
const RANK_FULL_ACCESS: u8 = 3;
/// Rank of the most restrictive interaction mode.
const RANK_PLAN: u8 = 0;
const RANK_DEFAULT: u8 = 1;

/// How much freedom an agent has, lowest to highest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeMode {
    ApprovalRequired,
    AutoAcceptEdits,
    Auto,
    FullAccess,
}

impl RuntimeMode {
    fn rank(self) -> u8 {
        match self {
            Self::ApprovalRequired => RANK_APPROVAL_REQUIRED,
            Self::AutoAcceptEdits => RANK_AUTO_ACCEPT_EDITS,
            Self::Auto => RANK_AUTO,
            Self::FullAccess => RANK_FULL_ACCESS,
        }
    }
}

/// Whether `mode` grants more than `ceiling`; no ceiling allows every mode.
pub fn is_runtime_mode_above(mode: RuntimeMode, ceiling: Option<RuntimeMode>) -> bool {
    ceiling.is_some_and(|c| mode.rank() > c.rank())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InteractionMode {
    Plan,
    Default,
}

impl InteractionMode {
    fn rank(self) -> u8 {
        match self {
            Self::Plan => RANK_PLAN,
            Self::Default => RANK_DEFAULT,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DispatchModes {
    pub runtime_mode: RuntimeMode,
    pub interaction_mode: InteractionMode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExceededMode {
    Runtime,
    Interaction,
}

/// Which mode of `modes` exceeds `limit`, runtime checked first. A child
/// delegate is checked against its parent's modes with this same function.
pub fn exceeded_dispatch_mode_limit(
    limit: DispatchModes,
    modes: DispatchModes,
) -> Option<ExceededMode> {
    if is_runtime_mode_above(modes.runtime_mode, Some(limit.runtime_mode)) {
        Some(ExceededMode::Runtime)
    } else if modes.interaction_mode.rank() > limit.interaction_mode.rank() {
        Some(ExceededMode::Interaction)
    } else {
        None
    }
}

/// The administrator's `limits.max_runtime_mode`; applies to every caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeModeCeiling {
    pub organization: String,
    pub max_runtime_mode: RuntimeMode,
}

/// A caller's limit, lowered to the ceiling when it would otherwise exceed it.
pub fn narrow_to_ceiling(
    limit: Option<DispatchModes>,
    ceiling: Option<&RuntimeModeCeiling>,
) -> Option<DispatchModes> {
    let limit = limit?;
    match ceiling {
        Some(c) if is_runtime_mode_above(limit.runtime_mode, Some(c.max_runtime_mode)) => {
            Some(DispatchModes {
                runtime_mode: c.max_runtime_mode,
                ..limit
            })
        }
        _ => Some(limit),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DomainEvent {
    ThreadCreated {
        thread_id: String,
        runtime_mode: RuntimeMode,
    },
    ThreadRuntimeModeUpdated {
        thread_id: String,
        runtime_mode: RuntimeMode,
    },
    RunCreated {
        thread_id: String,
    },
    RunAttemptCreated {
        thread_id: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CeilingRefusalKind {
    /// A thread would be created in, or switched to, the mode.
    Mode,
    /// A turn would run in the mode.
    Turn,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeModeCeilingRefusal {
    pub thread_id: String,
    pub runtime_mode: RuntimeMode,
    pub refused: CeilingRefusalKind,
}

/// What a planned command would do above the ceiling, judged by its events.
/// `runtime_modes` holds the committed mode of each thread a planned run
/// belongs to. Lowering a mode, and commands that start no work, stay open on
/// a thread above the ceiling so its user can get back under.
pub fn runtime_mode_ceiling_refusal(
    max_runtime_mode: RuntimeMode,
    events: &[DomainEvent],
    runtime_modes: &HashMap<String, RuntimeMode>,
) -> Option<RuntimeModeCeilingRefusal> {
    let mut planned = runtime_modes.clone();
    for event in events {
        match event {
            DomainEvent::ThreadCreated {
                thread_id,
                runtime_mode,
            }
            | DomainEvent::ThreadRuntimeModeUpdated {
                thread_id,
                runtime_mode,
            } => {
                planned.insert(thread_id.clone(), *runtime_mode);
                if is_runtime_mode_above(*runtime_mode, Some(max_runtime_mode)) {
                    return Some(RuntimeModeCeilingRefusal {
                        thread_id: thread_id.clone(),
                        runtime_mode: *runtime_mode,
                        refused: CeilingRefusalKind::Mode,
                    });
                }
            }
            DomainEvent::RunCreated { thread_id }
            | DomainEvent::RunAttemptCreated { thread_id } => {
                if let Some(mode) = planned.get(thread_id)
                    && is_runtime_mode_above(*mode, Some(max_runtime_mode))
                {
                    return Some(RuntimeModeCeilingRefusal {
                        thread_id: thread_id.clone(),
                        runtime_mode: *mode,
                        refused: CeilingRefusalKind::Turn,
                    });
                }
            }
        }
    }
    None
}

/// Threads whose committed mode `runtime_mode_ceiling_refusal` needs: those a
/// planned run belongs to, excluding threads created by the same plan.
pub fn threads_starting_work(events: &[DomainEvent]) -> HashSet<String> {
    let mut created = HashSet::new();
    let mut starting = HashSet::new();
    for event in events {
        match event {
            DomainEvent::ThreadCreated { thread_id, .. } => {
                created.insert(thread_id.clone());
            }
            DomainEvent::RunCreated { thread_id }
            | DomainEvent::RunAttemptCreated { thread_id }
                if !created.contains(thread_id) =>
            {
                starting.insert(thread_id.clone());
            }
            _ => {}
        }
    }
    starting
}

#[cfg(test)]
mod tests {
    use super::*;
    use InteractionMode::{Default, Plan};
    use RuntimeMode::{ApprovalRequired, Auto, AutoAcceptEdits, FullAccess};

    const MODES: [RuntimeMode; 4] = [ApprovalRequired, AutoAcceptEdits, Auto, FullAccess];

    fn m(r: RuntimeMode, i: InteractionMode) -> DispatchModes {
        DispatchModes {
            runtime_mode: r,
            interaction_mode: i,
        }
    }
    fn ceiling(r: RuntimeMode) -> RuntimeModeCeiling {
        RuntimeModeCeiling {
            organization: "Example Corp".into(),
            max_runtime_mode: r,
        }
    }
    fn tid(s: &str) -> String {
        s.to_string()
    }

    #[test]
    fn runtime_rank_is_total_and_no_ceiling_allows_all() {
        for (i, a) in MODES.iter().enumerate() {
            assert!(!is_runtime_mode_above(*a, None));
            for (j, b) in MODES.iter().enumerate() {
                assert_eq!(is_runtime_mode_above(*a, Some(*b)), i > j);
            }
        }
    }

    #[test]
    fn child_cannot_exceed_parent_runtime_or_interaction() {
        let parent = m(ApprovalRequired, Plan);
        assert_eq!(
            exceeded_dispatch_mode_limit(parent, m(FullAccess, Plan)),
            Some(ExceededMode::Runtime)
        );
        assert_eq!(
            exceeded_dispatch_mode_limit(parent, m(ApprovalRequired, Default)),
            Some(ExceededMode::Interaction)
        );
        // Runtime is reported first when both exceed.
        assert_eq!(
            exceeded_dispatch_mode_limit(parent, m(Auto, Default)),
            Some(ExceededMode::Runtime)
        );
        assert_eq!(exceeded_dispatch_mode_limit(parent, parent), None);
        assert_eq!(
            exceeded_dispatch_mode_limit(m(FullAccess, Default), m(AutoAcceptEdits, Plan)),
            None
        );
    }

    #[test]
    fn narrow_lowers_only_above_ceiling() {
        let c = ceiling(AutoAcceptEdits);
        assert_eq!(narrow_to_ceiling(None, Some(&c)), None);
        let full = m(FullAccess, Default);
        assert_eq!(narrow_to_ceiling(Some(full), None), Some(full));
        assert_eq!(
            narrow_to_ceiling(Some(full), Some(&c)),
            Some(m(AutoAcceptEdits, Default))
        );
        let at = m(AutoAcceptEdits, Plan);
        assert_eq!(narrow_to_ceiling(Some(at), Some(&c)), Some(at));
        let below = m(ApprovalRequired, Plan);
        assert_eq!(narrow_to_ceiling(Some(below), Some(&c)), Some(below));
    }

    #[test]
    fn refuses_thread_create_or_mode_raise_above_ceiling() {
        let none = HashMap::new();
        let create = [DomainEvent::ThreadCreated {
            thread_id: tid("t"),
            runtime_mode: FullAccess,
        }];
        assert_eq!(
            runtime_mode_ceiling_refusal(AutoAcceptEdits, &create, &none),
            Some(RuntimeModeCeilingRefusal {
                thread_id: tid("t"),
                runtime_mode: FullAccess,
                refused: CeilingRefusalKind::Mode
            })
        );
        let raise = [DomainEvent::ThreadRuntimeModeUpdated {
            thread_id: tid("t"),
            runtime_mode: Auto,
        }];
        assert_eq!(
            runtime_mode_ceiling_refusal(AutoAcceptEdits, &raise, &none).map(|r| r.refused),
            Some(CeilingRefusalKind::Mode)
        );
        let to_ceiling = [DomainEvent::ThreadRuntimeModeUpdated {
            thread_id: tid("t"),
            runtime_mode: AutoAcceptEdits,
        }];
        assert_eq!(
            runtime_mode_ceiling_refusal(AutoAcceptEdits, &to_ceiling, &none),
            None
        );
    }

    #[test]
    fn refuses_turns_on_raised_thread_until_lowered() {
        let committed = HashMap::from([(tid("t"), FullAccess)]);
        let run = [DomainEvent::RunCreated {
            thread_id: tid("t"),
        }];
        assert_eq!(
            runtime_mode_ceiling_refusal(AutoAcceptEdits, &run, &committed).map(|r| r.refused),
            Some(CeilingRefusalKind::Turn)
        );
        let attempt = [DomainEvent::RunAttemptCreated {
            thread_id: tid("t"),
        }];
        assert!(runtime_mode_ceiling_refusal(AutoAcceptEdits, &attempt, &committed).is_some());
        // Lowering then running in the same plan is allowed.
        let lower_then_run = [
            DomainEvent::ThreadRuntimeModeUpdated {
                thread_id: tid("t"),
                runtime_mode: ApprovalRequired,
            },
            DomainEvent::RunCreated {
                thread_id: tid("t"),
            },
        ];
        assert_eq!(
            runtime_mode_ceiling_refusal(AutoAcceptEdits, &lower_then_run, &committed),
            None
        );
        // Commands that start no work stay open.
        assert_eq!(
            runtime_mode_ceiling_refusal(AutoAcceptEdits, &[], &committed),
            None
        );
    }

    #[test]
    fn run_on_unknown_thread_is_not_refused() {
        let run = [DomainEvent::RunCreated {
            thread_id: tid("unknown"),
        }];
        assert_eq!(
            runtime_mode_ceiling_refusal(ApprovalRequired, &run, &HashMap::new()),
            None
        );
    }

    #[test]
    fn threads_starting_work_excludes_threads_created_in_plan() {
        let events = [
            DomainEvent::RunCreated {
                thread_id: tid("old"),
            },
            DomainEvent::ThreadCreated {
                thread_id: tid("new"),
                runtime_mode: Auto,
            },
            DomainEvent::RunCreated {
                thread_id: tid("new"),
            },
            DomainEvent::RunAttemptCreated {
                thread_id: tid("old2"),
            },
        ];
        let got = threads_starting_work(&events);
        assert_eq!(got, HashSet::from([tid("old"), tid("old2")]));
        assert!(threads_starting_work(&[]).is_empty());
    }
}
