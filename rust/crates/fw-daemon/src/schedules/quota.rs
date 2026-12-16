//! Quota holds, orchestrator exemptions and recovery timing.

use super::*;
pub(crate) use fw_contract::delegation_contract::ExecutionRole;
use std::collections::BTreeMap;

pub(super) const MIN_QUOTA_RECOVERY_DELAY_SECS: i64 = 30;
pub(super) const MAX_QUOTA_RECOVERY_DELAY_SECS: i64 = 15 * 60;
const QUOTA_RECOVERY_CADENCE_DIVISOR: i64 = 2;
pub(super) const MILLIS_PER_SECOND: i64 = 1000;

/// The role a schedule occurrence runs as, decided from its stored routing and
/// never from its name or label. Only a non-core console run on the `thread`
/// route delivered to the Main Console executes as the orchestrator. Direct,
/// Delegate, `work_thread`, backlog and core runs are workers, which stay
/// subject to worker pacing and holds.
pub(crate) fn schedule_execution_role(
    execution_mode: ExecutionMode,
    category: ScheduleCategory,
    route: super::RunRoute,
    has_core: bool,
    target_thread_id: Option<&str>,
) -> ExecutionRole {
    let main_console = target_thread_id.is_none_or(crate::threads::is_main_console_id);
    if execution_mode == ExecutionMode::Console
        && route == super::RunRoute::Thread
        && !has_core
        && category != ScheduleCategory::ModelCalibration
        && main_console
    {
        ExecutionRole::Orchestrator
    } else {
        ExecutionRole::Worker
    }
}

impl ScheduleRecord {
    pub(crate) fn execution_role(&self) -> ExecutionRole {
        schedule_execution_role(
            self.execution_mode,
            self.category,
            self.route,
            self.core_id.is_some(),
            self.target_thread_id.as_deref(),
        )
    }
}

impl DueScheduleRun {
    pub(crate) fn execution_role(&self) -> ExecutionRole {
        schedule_execution_role(
            self.execution_mode,
            self.category,
            self.routing.route,
            self.core_id.is_some(),
            self.target_thread_id.as_deref(),
        )
    }
}

/// A fresh quota snapshot for a tick. Only exhausted or rate-limited providers
/// with a known reset belong in the map. Missing entries leave cadence intact.
#[derive(Default)]
pub struct ScheduleQuotaWindows {
    pub(crate) reset_by_provider_ms: BTreeMap<String, i64>,
}

impl ScheduleQuotaWindows {
    pub(super) fn schedule_reset_ms(&self, record: &ScheduleRecord) -> Option<i64> {
        // Backlog occurrences start no AI run, so no provider quota can hold them.
        if record.route == super::RunRoute::Backlog
            || record.execution_role().exempt_from_worker_pacing()
        {
            return None;
        }
        if record.core_id.is_none() {
            if record.compute.is_some() && record.category != ScheduleCategory::ModelCalibration {
                return self.compute_reset_ms(record.provider.as_deref(), record.compute);
            }
            if record.execution_mode == ExecutionMode::Console && !record.use_schedule_provider {
                return None;
            }
        }
        self.reset_at_ms(record.provider.as_deref())
    }

    pub(super) fn compute_reset_ms(
        &self,
        provider: Option<&str>,
        compute: Option<fw_core::policy_eval::compute::ComputeContext>,
    ) -> Option<i64> {
        if let Some(context) = compute
            && provider.is_none_or(|p| p.eq_ignore_ascii_case(LOOP_PROVIDER_AUTO))
        {
            // A cloud hold cannot defer a local opportunity or a replan.
            if context.permits_loopback()
                || context.stall_count >= fw_core::policy_eval::compute::REPLAN_STALL_COUNT
            {
                return None;
            }
            let target = if context.trigger().is_some() {
                "codex"
            } else {
                LOOP_PROVIDER_AUTO
            };
            return self.reset_by_provider_ms.get(target).copied();
        }
        self.reset_at_ms(provider)
    }

    pub(super) fn reset_at_ms(&self, provider: Option<&str>) -> Option<i64> {
        let provider = provider
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .filter(|provider| !provider.is_empty());
        // Settings expresses a preference. Only the aggregate Auto window
        // (all enabled candidates exhausted) can hold an unpinned occurrence.
        self.reset_by_provider_ms
            .get(provider.as_deref().unwrap_or(LOOP_PROVIDER_AUTO))
            .copied()
    }
}

/// Return a recovery fire only when the known reset window affects this due
/// occurrence and the recovery time is still in the future.
pub(super) fn quota_recovery_fire_ms(
    cadence: &ScheduleCadence,
    scheduled_for_ms: i64,
    now_ms: i64,
    reset_at_ms: Option<i64>,
    role: ExecutionRole,
) -> Option<i64> {
    let reset_at_ms = reset_at_ms
        .filter(|&reset| reset >= scheduled_for_ms && !role.exempt_from_worker_pacing())?;
    let next_ms = compute_next_run_ms(cadence, scheduled_for_ms).ok()?;
    let half_cadence_ms = next_ms.checked_sub(scheduled_for_ms)? / QUOTA_RECOVERY_CADENCE_DIVISOR;
    let delay_ms = half_cadence_ms.clamp(
        MIN_QUOTA_RECOVERY_DELAY_SECS * MILLIS_PER_SECOND,
        MAX_QUOTA_RECOVERY_DELAY_SECS * MILLIS_PER_SECOND,
    );
    let recovery_ms = reset_at_ms.saturating_add(delay_ms);
    (recovery_ms > now_ms).then_some(recovery_ms)
}
