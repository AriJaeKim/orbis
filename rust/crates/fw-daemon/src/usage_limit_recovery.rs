//! Pure decision core for auto-resuming runs held on a provider usage limit.
//!
//! A failed thread whose last error was a usage limit is first *armed* (the reset time is
//! recorded against its latest run). Once the window resets, an armed auto-resume thread gets a
//! single deterministic "continue" dispatch. A window that had already expired when the failure
//! was recorded never arms, so a fresh failure cannot start a retry loop. No I/O, no clock reads:
//! callers pass `now_ms` and epoch-millisecond timestamps.
//!
//! Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.)
//! (`apps/server/src/orchestration-v2/UsageLimitRecoveryWorker.ts`).
#![forbid(unsafe_code)]

/// Longest an already-reset window may sit unarmed before it is considered stale (24 hours).
pub const MAX_OVERDUE_ARM_MS: i64 = 24 * 60 * 60 * 1000;
/// Error class that marks a usage-limit failure.
pub const USAGE_LIMIT_ERROR_CLASS: &str = "usage_limit";
/// Error class that marks a provider outage. Its reset time is the next allowed replay.
pub const PROVIDER_OUTAGE_ERROR_CLASS: &str = "provider_outage";
/// Prompt sent when a held run is resumed.
pub const RESUME_TEXT: &str = "Continue where you left off.";
const FAILED_STATUS: &str = "failed";
const SETTLED_OVERRIDE: &str = "settled";
const ARM_PREFIX: &str = "limit-arm";
const RESUME_PREFIX: &str = "limit-resume";
const OUTAGE_ARM_PREFIX: &str = "outage-arm";
const OUTAGE_RESUME_PREFIX: &str = "outage-resume";
const LEGACY_REQUEST_ID: &str = "legacy";

/// Recovery state already recorded on a thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LimitRecoveryState {
    pub run_id: String,
    pub reset_at_ms: i64,
    pub auto_resume: bool,
    pub snooze: bool,
    pub request_id: Option<String>,
}

/// Projection of a thread, as needed to decide recovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LimitRecoveryCandidate {
    pub id: String,
    pub status: String,
    pub last_error_class: Option<String>,
    /// Reset time reported by the provider; `None` when absent or unparseable.
    pub usage_limit_reset_at_ms: Option<i64>,
    pub latest_run_id: Option<String>,
    pub latest_run_completed_at_ms: Option<i64>,
    pub updated_at_ms: i64,
    pub archived: bool,
    pub settled_override: Option<String>,
    pub has_pending_runtime_request: bool,
    pub limit_recovery: Option<LimitRecoveryState>,
    pub snoozed_until_ms: Option<i64>,
}

/// Recovery state to record when arming.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArmedRecovery {
    pub run_id: String,
    pub reset_at_ms: i64,
    pub auto_resume: bool,
    pub snooze: bool,
}

/// Command the sweep should issue for a candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LimitRecoveryCommand {
    /// Record the reset window against the latest run (held until reset).
    Arm {
        command_id: String,
        thread_id: String,
        limit_recovery: ArmedRecovery,
    },
    /// Resume the run now that the window has reset.
    Resume {
        command_id: String,
        message_id: String,
        thread_id: String,
        continuation_of_run_id: String,
        recovery_request_id: Option<String>,
        text: &'static str,
    },
}

/// Decide what, if anything, to do for `thread` at `now_ms`.
pub fn limit_recovery_command(
    thread: &LimitRecoveryCandidate,
    auto_resume: bool,
    now_ms: i64,
    snooze: bool,
) -> Option<LimitRecoveryCommand> {
    let (arm_prefix, resume_prefix) = match thread.last_error_class.as_deref()? {
        USAGE_LIMIT_ERROR_CLASS => (ARM_PREFIX, RESUME_PREFIX),
        PROVIDER_OUTAGE_ERROR_CLASS => (OUTAGE_ARM_PREFIX, OUTAGE_RESUME_PREFIX),
        _ => return None,
    };
    if thread.status != FAILED_STATUS
        || thread.archived
        || thread.settled_override.as_deref() == Some(SETTLED_OVERRIDE)
        || thread.has_pending_runtime_request
    {
        return None;
    }
    let run_id = thread
        .latest_run_id
        .as_deref()
        .filter(|id| !id.is_empty())?;
    let reset_ms = thread.usage_limit_reset_at_ms?;
    // An already-expired window reported with a fresh failure cannot start a retry loop.
    let failed_at = thread
        .latest_run_completed_at_ms
        .unwrap_or(thread.updated_at_ms);
    if reset_ms <= failed_at {
        return None;
    }
    let identity = format!("{}:{}:{}", thread.id, run_id, reset_ms);
    let recovery = thread.limit_recovery.as_ref();
    let armed = recovery.filter(|r| r.run_id == run_id && r.reset_at_ms == reset_ms);
    let Some(recovery) = armed else {
        if now_ms.saturating_sub(reset_ms) > MAX_OVERDUE_ARM_MS {
            return None;
        }
        if !auto_resume && (!snooze || reset_ms <= now_ms) {
            return None;
        }
        return Some(LimitRecoveryCommand::Arm {
            command_id: format!("{arm_prefix}:{identity}"),
            thread_id: thread.id.clone(),
            limit_recovery: ArmedRecovery {
                run_id: run_id.to_string(),
                reset_at_ms: reset_ms,
                auto_resume,
                snooze: snooze && reset_ms > now_ms,
            },
        });
    };
    if !recovery.auto_resume
        || reset_ms > now_ms
        || thread.snoozed_until_ms.is_some_and(|until| until > now_ms)
    {
        return None;
    }
    let delivery = format!(
        "{identity}:{}",
        recovery.request_id.as_deref().unwrap_or(LEGACY_REQUEST_ID)
    );
    Some(LimitRecoveryCommand::Resume {
        command_id: format!("{resume_prefix}:{delivery}"),
        message_id: format!("{resume_prefix}:{delivery}"),
        thread_id: thread.id.clone(),
        continuation_of_run_id: run_id.to_string(),
        recovery_request_id: recovery.request_id.clone(),
        text: RESUME_TEXT,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR_MS: i64 = 60 * 60 * 1000;
    const DAY_MS: i64 = 24 * HOUR_MS;
    const NOW_MS: i64 = 1_792_411_200_000;

    fn failed_thread(failed_ago_ms: i64, reset_ago_ms: i64) -> LimitRecoveryCandidate {
        let failed_at = NOW_MS - failed_ago_ms;
        LimitRecoveryCandidate {
            id: "thread:limited".into(),
            status: "failed".into(),
            last_error_class: Some("usage_limit".into()),
            usage_limit_reset_at_ms: Some(NOW_MS - reset_ago_ms),
            latest_run_id: Some("run:limited".into()),
            latest_run_completed_at_ms: Some(failed_at),
            updated_at_ms: failed_at,
            archived: false,
            settled_override: None,
            has_pending_runtime_request: false,
            limit_recovery: None,
            snoozed_until_ms: None,
        }
    }

    fn armed(thread: &mut LimitRecoveryCandidate, auto_resume: bool, request: Option<&str>) {
        thread.limit_recovery = Some(LimitRecoveryState {
            run_id: thread.latest_run_id.clone().unwrap(),
            reset_at_ms: thread.usage_limit_reset_at_ms.unwrap(),
            auto_resume,
            snooze: false,
            request_id: request.map(str::to_string),
        });
    }

    #[test]
    fn a_provider_outage_uses_its_own_ids() {
        let mut thread = failed_thread(HOUR_MS, 0);
        thread.last_error_class = Some(PROVIDER_OUTAGE_ERROR_CLASS.into());
        let Some(LimitRecoveryCommand::Arm { command_id, .. }) =
            limit_recovery_command(&thread, true, NOW_MS, false)
        else {
            panic!("expected arm");
        };
        assert!(command_id.starts_with("outage-arm:thread:limited:run:limited:"));
        armed(&mut thread, true, None);
        let Some(LimitRecoveryCommand::Resume { command_id, message_id, .. }) =
            limit_recovery_command(&thread, true, NOW_MS, false)
        else {
            panic!("expected resume");
        };
        assert!(command_id.starts_with("outage-resume:") && message_id == command_id);
    }

    #[test]
    fn does_not_freshly_arm_failure_whose_reset_passed_days_ago() {
        let thread = failed_thread(5 * DAY_MS, 4 * DAY_MS);
        assert_eq!(limit_recovery_command(&thread, true, NOW_MS, false), None);
        assert_eq!(limit_recovery_command(&thread, true, NOW_MS, true), None);
    }

    #[test]
    fn still_arms_failure_whose_reset_only_just_passed() {
        let thread = failed_thread(6 * HOUR_MS, HOUR_MS);
        assert!(matches!(
            limit_recovery_command(&thread, true, NOW_MS, false),
            Some(LimitRecoveryCommand::Arm { .. })
        ));
    }

    #[test]
    fn arm_boundary_is_exactly_max_overdue() {
        let at = failed_thread(2 * DAY_MS, MAX_OVERDUE_ARM_MS);
        assert!(limit_recovery_command(&at, true, NOW_MS, false).is_some());
        let past = failed_thread(2 * DAY_MS, MAX_OVERDUE_ARM_MS + 1);
        assert_eq!(limit_recovery_command(&past, true, NOW_MS, false), None);
    }

    #[test]
    fn expired_window_before_fresh_failure_never_arms() {
        // Reset at or before the failure time: retry-loop guard.
        let mut thread = failed_thread(HOUR_MS, 2 * HOUR_MS);
        assert_eq!(limit_recovery_command(&thread, true, NOW_MS, false), None);
        thread.usage_limit_reset_at_ms = Some(NOW_MS - HOUR_MS);
        assert_eq!(limit_recovery_command(&thread, true, NOW_MS, false), None);
    }

    #[test]
    fn failure_time_falls_back_to_updated_at() {
        let mut thread = failed_thread(HOUR_MS, -HOUR_MS);
        thread.latest_run_completed_at_ms = None;
        thread.updated_at_ms = NOW_MS + 2 * HOUR_MS;
        assert_eq!(limit_recovery_command(&thread, true, NOW_MS, false), None);
    }

    #[test]
    fn future_reset_arms_with_auto_resume_and_snooze_flag() {
        let thread = failed_thread(HOUR_MS, -HOUR_MS);
        let Some(LimitRecoveryCommand::Arm {
            command_id,
            thread_id,
            limit_recovery,
        }) = limit_recovery_command(&thread, true, NOW_MS, true)
        else {
            panic!("expected arm");
        };
        assert_eq!(
            command_id,
            format!("limit-arm:thread:limited:run:limited:{}", NOW_MS + HOUR_MS)
        );
        assert_eq!(thread_id, "thread:limited");
        assert!(limit_recovery.auto_resume && limit_recovery.snooze);
    }

    #[test]
    fn snooze_only_arms_future_windows() {
        let future = failed_thread(HOUR_MS, -HOUR_MS);
        let Some(LimitRecoveryCommand::Arm { limit_recovery, .. }) =
            limit_recovery_command(&future, false, NOW_MS, true)
        else {
            panic!("expected arm");
        };
        assert!(!limit_recovery.auto_resume && limit_recovery.snooze);
        assert_eq!(limit_recovery_command(&future, false, NOW_MS, false), None);
        let past = failed_thread(6 * HOUR_MS, HOUR_MS);
        assert_eq!(limit_recovery_command(&past, false, NOW_MS, true), None);
    }

    #[test]
    fn past_window_arms_with_snooze_cleared() {
        let thread = failed_thread(6 * HOUR_MS, HOUR_MS);
        let Some(LimitRecoveryCommand::Arm { limit_recovery, .. }) =
            limit_recovery_command(&thread, true, NOW_MS, true)
        else {
            panic!("expected arm");
        };
        assert!(!limit_recovery.snooze);
    }

    #[test]
    fn ineligible_threads_yield_nothing() {
        let base = failed_thread(6 * HOUR_MS, HOUR_MS);
        let mutations: Vec<fn(&mut LimitRecoveryCandidate)> = vec![
            |t| t.status = "completed".into(),
            |t| t.last_error_class = Some("rate_limit".into()),
            |t| t.last_error_class = None,
            |t| t.latest_run_id = None,
            |t| t.latest_run_id = Some(String::new()),
            |t| t.usage_limit_reset_at_ms = None,
            |t| t.archived = true,
            |t| t.settled_override = Some("settled".into()),
            |t| t.has_pending_runtime_request = true,
        ];
        for mutate in mutations {
            let mut thread = base.clone();
            mutate(&mut thread);
            assert_eq!(limit_recovery_command(&thread, true, NOW_MS, true), None);
        }
        let mut other_override = base;
        other_override.settled_override = Some("unsettled".into());
        assert!(limit_recovery_command(&other_override, true, NOW_MS, false).is_some());
    }

    #[test]
    fn armed_thread_resumes_after_reset() {
        let mut thread = failed_thread(6 * HOUR_MS, HOUR_MS);
        armed(&mut thread, true, None);
        let Some(LimitRecoveryCommand::Resume {
            command_id,
            message_id,
            continuation_of_run_id,
            recovery_request_id,
            text,
            ..
        }) = limit_recovery_command(&thread, true, NOW_MS, false)
        else {
            panic!("expected resume");
        };
        assert!(command_id.ends_with(":legacy"));
        assert_eq!(command_id, message_id);
        assert_eq!(continuation_of_run_id, "run:limited");
        assert_eq!(recovery_request_id, None);
        assert_eq!(text, RESUME_TEXT);
    }

    #[test]
    fn resume_identity_includes_request_id() {
        let mut thread = failed_thread(6 * HOUR_MS, HOUR_MS);
        armed(&mut thread, true, Some("req-1"));
        let Some(LimitRecoveryCommand::Resume {
            command_id,
            recovery_request_id,
            ..
        }) = limit_recovery_command(&thread, true, NOW_MS, false)
        else {
            panic!("expected resume");
        };
        assert!(command_id.starts_with("limit-resume:thread:limited:run:limited:"));
        assert!(command_id.ends_with(":req-1"));
        assert_eq!(recovery_request_id.as_deref(), Some("req-1"));
    }

    #[test]
    fn resume_is_deterministic_for_dedupe() {
        let mut thread = failed_thread(6 * HOUR_MS, HOUR_MS);
        armed(&mut thread, true, Some("r"));
        assert_eq!(
            limit_recovery_command(&thread, true, NOW_MS, false),
            limit_recovery_command(&thread, true, NOW_MS + HOUR_MS, false)
        );
    }

    #[test]
    fn armed_thread_holds_until_reset() {
        let mut thread = failed_thread(HOUR_MS, -HOUR_MS);
        armed(&mut thread, true, None);
        assert_eq!(limit_recovery_command(&thread, true, NOW_MS, false), None);
        let reset = NOW_MS + HOUR_MS;
        assert_eq!(
            limit_recovery_command(&thread, true, reset - 1, false),
            None
        );
        assert!(matches!(
            limit_recovery_command(&thread, true, reset, false),
            Some(LimitRecoveryCommand::Resume { .. })
        ));
    }

    #[test]
    fn armed_without_auto_resume_never_resumes() {
        let mut thread = failed_thread(6 * HOUR_MS, HOUR_MS);
        armed(&mut thread, false, None);
        assert_eq!(limit_recovery_command(&thread, true, NOW_MS, false), None);
    }

    #[test]
    fn snoozed_until_blocks_resume_until_it_passes() {
        let mut thread = failed_thread(6 * HOUR_MS, HOUR_MS);
        armed(&mut thread, true, None);
        thread.snoozed_until_ms = Some(NOW_MS + 1);
        assert_eq!(limit_recovery_command(&thread, true, NOW_MS, false), None);
        thread.snoozed_until_ms = Some(NOW_MS);
        assert!(limit_recovery_command(&thread, true, NOW_MS, false).is_some());
    }

    #[test]
    fn stale_arming_for_other_run_or_reset_rearms() {
        let mut thread = failed_thread(6 * HOUR_MS, HOUR_MS);
        armed(&mut thread, true, None);
        thread.limit_recovery.as_mut().unwrap().run_id = "run:older".into();
        assert!(matches!(
            limit_recovery_command(&thread, true, NOW_MS, false),
            Some(LimitRecoveryCommand::Arm { .. })
        ));
        armed(&mut thread, true, None);
        thread.limit_recovery.as_mut().unwrap().reset_at_ms -= 1;
        assert!(matches!(
            limit_recovery_command(&thread, true, NOW_MS, false),
            Some(LimitRecoveryCommand::Arm { .. })
        ));
    }

    #[test]
    fn extreme_timestamps_do_not_overflow() {
        let mut thread = failed_thread(HOUR_MS, -HOUR_MS);
        thread.usage_limit_reset_at_ms = Some(i64::MAX);
        assert!(limit_recovery_command(&thread, true, i64::MIN, false).is_some());
    }
}
