//! Quota holds, orchestrator exemptions and recovery timing.

use super::*;
use std::collections::BTreeMap;

pub(super) const MIN_QUOTA_RECOVERY_DELAY_SECS: i64 = 30;
pub(super) const MAX_QUOTA_RECOVERY_DELAY_SECS: i64 = 15 * 60;
const QUOTA_RECOVERY_CADENCE_DIVISOR: i64 = 2;
pub(super) const MILLIS_PER_SECOND: i64 = 1000;
const ORCHESTRATOR_LABELS: &[&str] = &[
    "main orchestrator",
    "main_orchestrator",
    "neon",
    "co1",
    "co2",
    "co3",
    "tc",
    "n",
    "c",
];

/// An orchestrator may continue coordinating work even when providers are held.
pub(crate) fn is_orchestrator(name: &str, target_thread_id: Option<&str>) -> bool {
    [Some(name), target_thread_id]
        .into_iter()
        .flatten()
        .any(|label| {
            let label = label.trim().to_ascii_lowercase();
            ORCHESTRATOR_LABELS.iter().any(|&role| {
                label.strip_prefix(role).is_some_and(|suffix| {
                    if role.len() == 1 {
                        suffix.is_empty() || suffix.starts_with([':', '/'])
                    } else {
                        suffix.is_empty()
                            || suffix.starts_with([' ', '-', '_', ':', '/', '\u{2014}'])
                    }
                })
            })
        })
}

/// A fresh quota snapshot for a tick. Only exhausted or rate-limited providers
/// with a known reset belong in the map. Missing entries leave cadence intact.
#[derive(Default)]
pub struct ScheduleQuotaWindows {
    pub(crate) default_provider: Option<String>,
    pub(crate) reset_by_provider_ms: BTreeMap<String, i64>,
}

impl ScheduleQuotaWindows {
    pub(super) fn schedule_reset_ms(&self, record: &ScheduleRecord) -> Option<i64> {
        // Backlog occurrences start no AI run, so no provider quota can hold them.
        if record.route == super::RunRoute::Backlog
            || (record.category != ScheduleCategory::ModelCalibration
                && is_orchestrator(&record.name, record.target_thread_id.as_deref()))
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
            .filter(|provider| !provider.is_empty() && provider != LOOP_PROVIDER_AUTO)
            .or_else(|| self.default_provider.clone());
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
    is_orchestrator: bool,
) -> Option<i64> {
    let reset_at_ms = reset_at_ms.filter(|&reset| reset >= scheduled_for_ms && !is_orchestrator)?;
    let next_ms = compute_next_run_ms(cadence, scheduled_for_ms).ok()?;
    let half_cadence_ms = next_ms.checked_sub(scheduled_for_ms)? / QUOTA_RECOVERY_CADENCE_DIVISOR;
    let delay_ms = half_cadence_ms.clamp(
        MIN_QUOTA_RECOVERY_DELAY_SECS * MILLIS_PER_SECOND,
        MAX_QUOTA_RECOVERY_DELAY_SECS * MILLIS_PER_SECOND,
    );
    let recovery_ms = reset_at_ms.saturating_add(delay_ms);
    (recovery_ms > now_ms).then_some(recovery_ms)
}
