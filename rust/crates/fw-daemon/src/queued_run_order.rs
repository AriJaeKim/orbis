//! Fair delivery order for queued runs.
//!
//! Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.)
//! (`apps/server/src/orchestration-v2/QueuedRunOrder.ts`).
//!
//! Queued runs fall into three lanes: user follow-ups, delegated completions
//! and wakes. Each lane keeps its own queue order (`queue_position`, then
//! `ordinal`); the lanes interleave by request time, so no lane can hold the
//! others back while more of it keeps arriving. Ties go to the earlier lane in
//! [`Lane`] declaration order (completion, then wake, then user), matching the
//! upstream tie-break where completions win over messages.
#![forbid(unsafe_code)]

/// Number of delivery lanes.
const LANE_COUNT: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    /// Automatic completion of a delegated child run (wins request-time ties).
    DelegatedCompletion,
    /// A scheduled or event-driven wake.
    Wake,
    /// A message the user queued.
    UserFollowUp,
}

impl Lane {
    const ALL: [Lane; LANE_COUNT] = [Lane::DelegatedCompletion, Lane::Wake, Lane::UserFollowUp];

    fn index(self) -> usize {
        match self {
            Self::DelegatedCompletion => 0,
            Self::Wake => 1,
            Self::UserFollowUp => 2,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueuedRun {
    pub id: String,
    pub ordinal: u64,
    /// Manual queue position; falls back to `ordinal` when absent.
    pub queue_position: Option<u64>,
    /// Request time, epoch milliseconds.
    pub requested_at_ms: i64,
    pub lane: Lane,
}

/// Whether a run was triggered automatically by a delegated completion.
pub fn is_automatic_completion_run(run: &QueuedRun) -> bool {
    run.lane == Lane::DelegatedCompletion
}

/// Queued runs in delivery order. Does not mutate the input.
pub fn queued_runs_in_delivery_order(runs: &[QueuedRun]) -> Vec<QueuedRun> {
    let mut lanes: [Vec<&QueuedRun>; LANE_COUNT] = Default::default();
    for run in runs {
        lanes[run.lane.index()].push(run);
    }
    for lane in &mut lanes {
        lane.sort_by_key(|r| (r.queue_position.unwrap_or(r.ordinal), r.ordinal));
    }
    let mut cursors = [0usize; LANE_COUNT];
    let mut ordered = Vec::with_capacity(runs.len());
    loop {
        // Earliest request among lane heads; strict `<` keeps declaration-order ties.
        let mut best: Option<Lane> = None;
        for lane in Lane::ALL {
            let Some(head) = lanes[lane.index()].get(cursors[lane.index()]) else {
                continue;
            };
            let better = match best {
                None => true,
                Some(b) => {
                    let current = lanes[b.index()][cursors[b.index()]];
                    head.requested_at_ms < current.requested_at_ms
                }
            };
            if better {
                best = Some(lane);
            }
        }
        match best {
            Some(lane) => {
                ordered.push(lanes[lane.index()][cursors[lane.index()]].clone());
                cursors[lane.index()] += 1;
            }
            None => return ordered,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS_PER_MINUTE: i64 = 60_000;
    const BASE_MS: i64 = 0;

    fn run(id: &str, ordinal: u64, pos: Option<u64>, minute: i64, lane: Lane) -> QueuedRun {
        QueuedRun {
            id: id.into(),
            ordinal,
            queue_position: pos,
            requested_at_ms: BASE_MS + minute * MS_PER_MINUTE,
            lane,
        }
    }
    fn ids(v: &[QueuedRun]) -> Vec<&str> {
        v.iter().map(|r| r.id.as_str()).collect()
    }

    #[test]
    fn upstream_completions_and_messages_in_request_order_keeping_manual_order() {
        // Times: 10:00 old, 10:02 moved, 09:59 earlier completion, 10:03 later completion.
        let runs = vec![
            run("old", 3, Some(2), 600, Lane::UserFollowUp),
            run("moved", 4, Some(1), 602, Lane::UserFollowUp),
            run(
                "earlier-completion",
                2,
                Some(3),
                599,
                Lane::DelegatedCompletion,
            ),
            run(
                "later-completion",
                5,
                Some(4),
                603,
                Lane::DelegatedCompletion,
            ),
        ];
        assert_eq!(
            ids(&queued_runs_in_delivery_order(&runs)),
            ["earlier-completion", "moved", "old", "later-completion"]
        );
    }

    #[test]
    fn empty_and_single_lane() {
        assert!(queued_runs_in_delivery_order(&[]).is_empty());
        let runs = vec![
            run("b", 2, None, 1, Lane::Wake),
            run("a", 1, None, 5, Lane::Wake),
        ];
        // Within a lane queue order wins over request time.
        assert_eq!(ids(&queued_runs_in_delivery_order(&runs)), ["a", "b"]);
    }

    #[test]
    fn ordinal_breaks_queue_position_ties() {
        let runs = vec![
            run("second", 2, Some(1), 0, Lane::UserFollowUp),
            run("first", 1, Some(1), 0, Lane::UserFollowUp),
        ];
        assert_eq!(
            ids(&queued_runs_in_delivery_order(&runs)),
            ["first", "second"]
        );
    }

    #[test]
    fn ties_prefer_completion_then_wake_then_user() {
        let runs = vec![
            run("user", 1, None, 7, Lane::UserFollowUp),
            run("wake", 2, None, 7, Lane::Wake),
            run("done", 3, None, 7, Lane::DelegatedCompletion),
        ];
        assert_eq!(
            ids(&queued_runs_in_delivery_order(&runs)),
            ["done", "wake", "user"]
        );
    }

    #[test]
    fn three_lanes_interleave_without_starvation() {
        let runs = vec![
            run("u1", 1, None, 1, Lane::UserFollowUp),
            run("u2", 2, None, 4, Lane::UserFollowUp),
            run("u3", 3, None, 7, Lane::UserFollowUp),
            run("c1", 4, None, 2, Lane::DelegatedCompletion),
            run("c2", 5, None, 5, Lane::DelegatedCompletion),
            run("w1", 6, None, 3, Lane::Wake),
            run("w2", 7, None, 6, Lane::Wake),
        ];
        assert_eq!(
            ids(&queued_runs_in_delivery_order(&runs)),
            ["u1", "c1", "w1", "u2", "c2", "w2", "u3"]
        );
    }

    #[test]
    fn exhausted_lane_drains_remaining_in_order() {
        let runs = vec![
            run("c1", 1, None, 100, Lane::DelegatedCompletion),
            run("u1", 2, None, 1, Lane::UserFollowUp),
            run("u2", 3, None, 2, Lane::UserFollowUp),
        ];
        assert_eq!(
            ids(&queued_runs_in_delivery_order(&runs)),
            ["u1", "u2", "c1"]
        );
    }

    #[test]
    fn input_is_not_mutated_and_completion_detection() {
        let runs = vec![
            run("c", 1, None, 1, Lane::DelegatedCompletion),
            run("u", 2, None, 0, Lane::UserFollowUp),
        ];
        let before = runs.clone();
        let _ = queued_runs_in_delivery_order(&runs);
        assert_eq!(runs, before);
        assert!(is_automatic_completion_run(&runs[0]));
        assert!(!is_automatic_completion_run(&runs[1]));
    }
}
