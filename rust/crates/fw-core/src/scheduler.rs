//! Deterministic scheduling primitives for native Fleet Watch jobs.
#![forbid(unsafe_code)]

/// The schedule attached to a [`ScheduledJob`]. Daily times are interpreted in UTC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScheduleKind {
    Interval { every_secs: u64 },
    Daily { hour: u8, minute: u8 },
}

const SECONDS_PER_DAY: u64 = 86_400;

fn daily_target_seconds(hour: u8, minute: u8) -> Option<u64> {
    (hour < 24 && minute < 60).then(|| u64::from(hour) * 3_600 + u64::from(minute) * 60)
}

/// A skip applies to one scheduled UTC instant in one revision of a job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SkipDisposition {
    pub job_revision: u64,
    pub skipped_occurrence_utc_ms: i64,
}

/// Serializable scheduling state for one daily job.
#[derive(Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct DailyOccurrenceState {
    pub skip: Option<SkipDisposition>,
    pub claimed_occurrence_utc_ms: Option<i64>,
}

/// The result of requesting a skip for a scheduled occurrence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipNextOutcome {
    Skipped,
    AlreadyClaimed,
}

/// Shelves the specified occurrence if it is newer than the last claim.
///
/// The caller supplies the current job revision and the scheduled UTC instant
/// (the schedule's target time, independent of when a tick runs). Apply requests
/// and ticks to the same state under exclusive access.
pub fn request_skip_next(
    state: &mut DailyOccurrenceState,
    job_revision: u64,
    scheduled_utc_occurrence: i64,
) -> SkipNextOutcome {
    if state
        .claimed_occurrence_utc_ms
        .is_some_and(|claimed| claimed >= scheduled_utc_occurrence)
    {
        return SkipNextOutcome::AlreadyClaimed;
    }

    state.skip = Some(SkipDisposition {
        job_revision,
        skipped_occurrence_utc_ms: scheduled_utc_occurrence,
    });
    SkipNextOutcome::Skipped
}

/// Claims a due daily occurrence and returns true only for the winning tick.
///
/// The caller must serialize access to the state and persist changes before
/// acknowledging a skip or dispatching a launch. Reload that state on restart.
pub fn evaluate_due_with_skip(
    job: &ScheduledJob,
    job_revision: u64,
    now_epoch_s: u64,
    state: &mut DailyOccurrenceState,
) -> bool {
    if !is_job_due(job, now_epoch_s) {
        return false;
    }

    // A due tick claims today's target even when it runs after that instant.
    let start_of_day = now_epoch_s - now_epoch_s % SECONDS_PER_DAY;
    let Some(scheduled_utc_occurrence) = next_daily_occurrence_utc_ms(job, start_of_day) else {
        return false;
    };
    if state
        .claimed_occurrence_utc_ms
        .is_some_and(|claimed| claimed >= scheduled_utc_occurrence)
        || state.skip
            == Some(SkipDisposition {
                job_revision,
                skipped_occurrence_utc_ms: scheduled_utc_occurrence,
            })
    {
        return false;
    }

    state.claimed_occurrence_utc_ms = Some(scheduled_utc_occurrence);
    true
}

/// A configured job and its last successful run time, expressed as Unix epoch seconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledJob {
    pub id: String,
    pub title: String,
    pub kind: ScheduleKind,
    pub enabled: bool,
    pub last_run_epoch_s: Option<u64>,
    pub prompt: String,
}

/// Returns the first daily schedule target at or after the given UTC time.
pub fn next_daily_occurrence_utc_ms(job: &ScheduledJob, now_epoch_s: u64) -> Option<i64> {
    let ScheduleKind::Daily { hour, minute } = job.kind else {
        return None;
    };
    let target = daily_target_seconds(hour, minute)?;
    let second_of_day = now_epoch_s % SECONDS_PER_DAY;
    let start_of_day = now_epoch_s - second_of_day;
    let offset = if second_of_day > target {
        SECONDS_PER_DAY + target
    } else {
        target
    };
    let scheduled_epoch_s = start_of_day.checked_add(offset)?;
    i64::try_from(scheduled_epoch_s).ok()?.checked_mul(1_000)
}

/// Returns whether `job` is due at `now_epoch_s`.
///
/// Invalid schedules and timestamps before the last run fail closed. An interval job
/// without a recorded run is immediately due; a daily job is due at or after its UTC
/// target time, provided it has not already run on that UTC day.
pub fn is_job_due(job: &ScheduledJob, now_epoch_s: u64) -> bool {
    if !job.enabled {
        return false;
    }

    match job.kind {
        ScheduleKind::Interval { every_secs } => {
            if every_secs < 60 {
                return false;
            }
            job.last_run_epoch_s.is_none_or(|last_run| {
                now_epoch_s
                    .checked_sub(last_run)
                    .is_some_and(|elapsed| elapsed >= every_secs)
            })
        }
        ScheduleKind::Daily { hour, minute } => {
            let Some(target) = daily_target_seconds(hour, minute) else {
                return false;
            };
            let second_of_day = now_epoch_s % SECONDS_PER_DAY;
            if second_of_day < target {
                return false;
            }
            job.last_run_epoch_s
                .is_none_or(|last_run| last_run / SECONDS_PER_DAY < now_epoch_s / SECONDS_PER_DAY)
        }
    }
}

/// Returns due jobs in the same order as `jobs`.
pub fn due_jobs(jobs: &[ScheduledJob], now_epoch_s: u64) -> Vec<&ScheduledJob> {
    jobs.iter()
        .filter(|job| is_job_due(job, now_epoch_s))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(kind: ScheduleKind, enabled: bool, last_run_epoch_s: Option<u64>) -> ScheduledJob {
        ScheduledJob {
            id: "job-1".into(),
            title: "Test job".into(),
            kind,
            enabled,
            last_run_epoch_s,
            prompt: "run the task".into(),
        }
    }

    #[test]
    fn interval_is_immediately_due_without_a_previous_run() {
        assert!(is_job_due(
            &job(ScheduleKind::Interval { every_secs: 60 }, true, None),
            0
        ));
    }

    #[test]
    fn interval_requires_full_duration_since_last_run() {
        let task = job(
            ScheduleKind::Interval { every_secs: 300 },
            true,
            Some(1_000),
        );
        assert!(!is_job_due(&task, 1_299));
        assert!(is_job_due(&task, 1_300));
        assert!(is_job_due(&task, 1_301));
    }

    #[test]
    fn interval_fails_closed_for_short_period_and_clock_rollback() {
        assert!(!is_job_due(
            &job(ScheduleKind::Interval { every_secs: 59 }, true, None),
            10_000
        ));
        assert!(!is_job_due(
            &job(ScheduleKind::Interval { every_secs: 60 }, true, Some(100)),
            99
        ));
    }

    #[test]
    fn interval_does_not_repeat_inside_its_window() {
        let task = job(ScheduleKind::Interval { every_secs: 60 }, true, Some(120));
        assert!(!is_job_due(&task, 179));
        assert!(is_job_due(&task, 180));
    }

    #[test]
    fn daily_is_due_at_target_and_only_once_per_utc_day() {
        let target = 2 * 86_400 + 9 * 3_600 + 30 * 60;
        let task = job(
            ScheduleKind::Daily {
                hour: 9,
                minute: 30,
            },
            true,
            None,
        );
        assert!(!is_job_due(&task, target - 1));
        assert!(is_job_due(&task, target));
        assert!(is_job_due(&task, target + 1));

        let already_ran = job(
            ScheduleKind::Daily {
                hour: 9,
                minute: 30,
            },
            true,
            Some(target),
        );
        assert!(!is_job_due(&already_ran, target + 60));
        assert!(is_job_due(&already_ran, target + 86_400));
    }

    #[test]
    fn daily_fails_closed_for_invalid_time_and_clock_rollback() {
        assert!(!is_job_due(
            &job(
                ScheduleKind::Daily {
                    hour: 24,
                    minute: 0
                },
                true,
                None
            ),
            200_000
        ));
        assert!(!is_job_due(
            &job(
                ScheduleKind::Daily {
                    hour: 0,
                    minute: 60
                },
                true,
                None
            ),
            200_000
        ));
        assert!(!is_job_due(
            &job(
                ScheduleKind::Daily { hour: 0, minute: 0 },
                true,
                Some(86_400)
            ),
            86_399
        ));
    }

    #[test]
    fn disabled_jobs_never_fire() {
        for kind in [
            ScheduleKind::Interval { every_secs: 60 },
            ScheduleKind::Daily { hour: 0, minute: 0 },
        ] {
            assert!(!is_job_due(&job(kind, false, None), 200_000));
        }
    }

    #[test]
    fn due_jobs_preserves_input_order_and_filters_not_due_jobs() {
        let jobs = vec![
            job(ScheduleKind::Interval { every_secs: 60 }, true, None),
            job(ScheduleKind::Interval { every_secs: 120 }, true, Some(100)),
            job(ScheduleKind::Daily { hour: 0, minute: 0 }, false, None),
        ];
        let due = due_jobs(&jobs, 220);
        assert_eq!(due.len(), 2);
        assert_eq!(due[0], &jobs[0]);
        assert_eq!(due[1], &jobs[1]);
    }

    const REVISION: u64 = 7;
    const TARGET: u64 = 2 * 86_400 + 9 * 3_600 + 30 * 60;
    const TARGET_MS: i64 = TARGET as i64 * 1_000;
    const NEXT_DAY: u64 = TARGET + 86_400;

    fn daily_job() -> ScheduledJob {
        job(
            ScheduleKind::Daily {
                hour: 9,
                minute: 30,
            },
            true,
            Some(TARGET - 86_400),
        )
    }

    fn restart(state: &DailyOccurrenceState) -> DailyOccurrenceState {
        serde_json::from_slice(&serde_json::to_vec(state).unwrap()).unwrap()
    }

    #[test]
    fn concurrent_ticks_skip_one_day_and_claim_once_after_restart() {
        use std::sync::{Barrier, Mutex};
        use std::thread;

        let task = daily_job();
        let mut state = DailyOccurrenceState::default();
        request_skip_next(&mut state, REVISION, TARGET_MS);
        let state = Mutex::new(restart(&state));

        let count_claims = |now| {
            let start = Barrier::new(8);
            thread::scope(|scope| {
                let ticks: Vec<_> = (0..8)
                    .map(|offset| {
                        let start = &start;
                        let state = &state;
                        let task = &task;
                        scope.spawn(move || {
                            start.wait();
                            evaluate_due_with_skip(
                                task,
                                REVISION,
                                now + offset,
                                &mut state.lock().unwrap(),
                            )
                        })
                    })
                    .collect();
                ticks
                    .into_iter()
                    .map(|tick| usize::from(tick.join().unwrap()))
                    .sum::<usize>()
            })
        };
        assert_eq!(count_claims(TARGET), 0);
        assert_eq!(state.lock().unwrap().claimed_occurrence_utc_ms, None);
        assert_eq!(count_claims(NEXT_DAY), 1);

        let mut restarted = restart(&state.into_inner().unwrap());
        assert_eq!(
            restarted.claimed_occurrence_utc_ms,
            Some(NEXT_DAY as i64 * 1_000)
        );
        assert!(!evaluate_due_with_skip(
            &task,
            REVISION,
            NEXT_DAY + 90,
            &mut restarted
        ));
        assert_eq!(task, daily_job());
    }

    #[test]
    fn claim_winning_the_race_leaves_existing_skip_state_intact() {
        let task = daily_job();
        let mut state = DailyOccurrenceState::default();
        request_skip_next(&mut state, REVISION, TARGET_MS - 86_400_000);
        assert!(evaluate_due_with_skip(&task, REVISION, TARGET, &mut state));
        let before = restart(&state);

        assert_eq!(
            request_skip_next(&mut state, REVISION, TARGET_MS),
            SkipNextOutcome::AlreadyClaimed
        );
        assert_eq!(state, before);
        assert!(!evaluate_due_with_skip(
            &task,
            REVISION,
            TARGET + 1,
            &mut state
        ));
        assert!(evaluate_due_with_skip(
            &task, REVISION, NEXT_DAY, &mut state
        ));
    }

    #[test]
    fn stale_skip_request_preserves_the_next_days_skip() {
        let task = daily_job();
        let mut state = DailyOccurrenceState::default();
        assert!(evaluate_due_with_skip(&task, REVISION, TARGET, &mut state));

        let next = next_daily_occurrence_utc_ms(&task, TARGET + 1).unwrap();
        assert_eq!(next, NEXT_DAY as i64 * 1_000);
        assert_eq!(
            request_skip_next(&mut state, REVISION, next),
            SkipNextOutcome::Skipped
        );
        let before = restart(&state);

        assert_eq!(
            request_skip_next(&mut state, REVISION, TARGET_MS - 86_400_000),
            SkipNextOutcome::AlreadyClaimed
        );
        assert_eq!(state, before);
        assert!(!evaluate_due_with_skip(
            &task,
            REVISION,
            NEXT_DAY + 1,
            &mut state
        ));
    }

    #[test]
    fn changing_revision_invalidates_the_skip_at_the_same_utc_time() {
        let task = daily_job();
        let mut state = DailyOccurrenceState::default();
        request_skip_next(&mut state, REVISION, TARGET_MS);
        assert!(evaluate_due_with_skip(
            &task,
            REVISION + 1,
            TARGET,
            &mut state
        ));
    }

    #[test]
    fn changing_scheduled_time_invalidates_the_skip_at_the_same_revision() {
        let mut task = daily_job();
        let mut state = DailyOccurrenceState::default();
        request_skip_next(&mut state, REVISION, TARGET_MS);
        task.kind = ScheduleKind::Daily {
            hour: 9,
            minute: 31,
        };
        assert!(!evaluate_due_with_skip(&task, REVISION, TARGET, &mut state));
        assert!(evaluate_due_with_skip(
            &task,
            REVISION,
            TARGET + 60,
            &mut state
        ));
    }
}
