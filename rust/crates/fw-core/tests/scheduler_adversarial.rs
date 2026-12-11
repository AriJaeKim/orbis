use fw_core::scheduler::{ScheduleKind, ScheduledJob, due_jobs, is_job_due};

const DAY: u64 = 86_400;

fn job(id: &str, kind: ScheduleKind, last_run_epoch_s: Option<u64>) -> ScheduledJob {
    ScheduledJob {
        id: id.into(),
        title: "Test job".into(),
        kind,
        enabled: true,
        last_run_epoch_s,
        prompt: "Run the task".into(),
    }
}

#[test]
fn maximum_interval_is_due_only_after_the_full_elapsed_duration() {
    let mut task = job(
        "max-interval",
        ScheduleKind::Interval {
            every_secs: u64::MAX,
        },
        None,
    );
    assert!(is_job_due(&task, 0));

    task.last_run_epoch_s = Some(0);
    assert!(!is_job_due(&task, 0));
    assert!(!is_job_due(&task, u64::MAX - 1));
    assert!(is_job_due(&task, u64::MAX));

    task.last_run_epoch_s = Some(1);
    assert!(!is_job_due(&task, u64::MAX));
}

#[test]
fn interval_at_maximum_timestamp_handles_exact_boundary_and_rollback() {
    let mut task = job(
        "end-of-range",
        ScheduleKind::Interval { every_secs: 60 },
        Some(u64::MAX - 60),
    );
    assert!(!is_job_due(&task, u64::MAX - 1));
    assert!(is_job_due(&task, u64::MAX));

    task.last_run_epoch_s = Some(u64::MAX);
    assert!(!is_job_due(&task, 0));
    assert!(!is_job_due(&task, u64::MAX - 1));
    assert!(!is_job_due(&task, u64::MAX));
}

#[test]
fn daily_midnight_handles_epoch_rollover_and_maximum_timestamp() {
    let mut task = job("midnight", ScheduleKind::Daily { hour: 0, minute: 0 }, None);
    assert!(is_job_due(&task, 0));
    assert!(is_job_due(&task, u64::MAX));

    task.last_run_epoch_s = Some(0);
    assert!(!is_job_due(&task, 0));
    assert!(!is_job_due(&task, DAY - 1));
    assert!(is_job_due(&task, DAY));

    let final_midnight = u64::MAX - u64::MAX % DAY;
    task.last_run_epoch_s = Some(final_midnight - 1);
    assert!(!is_job_due(&task, final_midnight - 1));
    assert!(is_job_due(&task, final_midnight));
    assert!(is_job_due(&task, u64::MAX));

    task.last_run_epoch_s = Some(u64::MAX);
    assert!(!is_job_due(&task, 0));
    assert!(!is_job_due(&task, final_midnight - 1));
    assert!(!is_job_due(&task, final_midnight));
    assert!(!is_job_due(&task, u64::MAX));
}

#[test]
fn last_daily_minute_of_final_complete_day_has_an_exact_due_second() {
    let final_midnight = u64::MAX - u64::MAX % DAY;
    let target = final_midnight - 60;
    let mut task = job(
        "late",
        ScheduleKind::Daily {
            hour: 23,
            minute: 59,
        },
        None,
    );
    assert!(!is_job_due(&task, target - 1));
    assert!(is_job_due(&task, target));
    assert!(is_job_due(&task, target + 1));
    assert!(!is_job_due(&task, final_midnight));

    task.last_run_epoch_s = Some(target);
    assert!(!is_job_due(&task, final_midnight - 1));
}

#[test]
fn invalid_schedule_fields_fail_closed_without_a_run_or_with_elapsed_time() {
    let invalid = [
        ScheduleKind::Interval { every_secs: 0 },
        ScheduleKind::Interval { every_secs: 59 },
        ScheduleKind::Daily {
            hour: 24,
            minute: 0,
        },
        ScheduleKind::Daily {
            hour: 0,
            minute: 60,
        },
        ScheduleKind::Daily {
            hour: u8::MAX,
            minute: u8::MAX,
        },
    ];

    for kind in invalid {
        for last_run in [None, Some(0)] {
            let task = job("invalid", kind, last_run);
            for now in [0, DAY - 1, u64::MAX] {
                assert!(
                    !is_job_due(&task, now),
                    "{kind:?} with last run {last_run:?} was due at {now}"
                );
            }
        }
    }
}

#[test]
fn due_jobs_preserves_input_order_and_treats_ids_as_opaque() {
    let interval = ScheduleKind::Interval { every_secs: 60 };
    let jobs = [
        job("z", interval, None),
        job("z", interval, Some(u64::MAX)),
        job("", interval, None),
        job("../job", interval, None),
        job("line\n\0", interval, None),
        job("z", interval, None),
    ];

    let due = due_jobs(&jobs, 0);
    let expected = [&jobs[0], &jobs[2], &jobs[3], &jobs[4], &jobs[5]];
    assert_eq!(due.len(), expected.len());
    for (actual, expected) in due.into_iter().zip(expected) {
        assert!(std::ptr::eq(actual, expected));
    }
}
