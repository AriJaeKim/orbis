//! Update the retry budget in the same transaction as the terminal receipt.
use super::*;
use fw_core::policy_eval::compute::{REPLAN_STALL_COUNT, RESCUE_STALL_COUNT};
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct StallState {
    // Also fences late completions from a replaced configuration.
    through_run: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    signature: Option<String>,
}

pub(super) fn replace(record: &mut ScheduleRecord) {
    record.stall = record
        .compute
        .filter(|_| record.run_count > 0)
        .map(|_| StallState {
            through_run: record.run_count,
            signature: None,
        });
}

fn signature(raw: &str) -> Option<String> {
    let redacted = crate::harness_api::redact_text(raw);
    let normalized = redacted
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let reason = normalized
        .strip_prefix(SCHEDULE_OUTCOME_ERROR_PREFIX)
        .unwrap_or(&normalized);
    // These are admission or control outcomes, not evidence that work stalled.
    const IGNORE: &[&str] = &[
        "busy",
        "cancelled",
        "canceled",
        "interrupted",
        "pacing",
        "on hold",
        "quota",
        "rate_limit",
        "rate limit",
        "hard_cap",
        "session_review_reserve",
        "replan_required",
        "waiting for console admission",
        "waiting for schedule admission",
        "already_running",
        "stale_telemetry",
        "schedule_snapshot_unavailable",
        "scheduled_thread_provider_unavailable",
        "project_provider_unavailable",
        "no_eligible_provider",
        "astra_unavailable",
        "no_tool_capable_provider",
        "local_request_limit",
        "host_ram_critical",
    ];
    if reason.is_empty() || IGNORE.iter().any(|marker| reason.contains(marker)) {
        return None;
    }
    Some(hex::encode(Sha256::digest(reason.as_bytes())))
}

pub(super) fn terminal(
    record: &mut ScheduleRecord,
    number: u64,
    status: OccurrenceStatus,
    text: &str,
) {
    if number != record.run_count {
        return;
    }
    // The last iteration completes at dispatch. It can still contribute to
    // compute escalation if the retry ladder refunds it, but must never pause.
    if record.status != ScheduleStatus::Completed
        && record.category == ScheduleCategory::CustomLoopAutopilot
        && record.execution_mode == ExecutionMode::Direct
        && status == OccurrenceStatus::Failed
        && text.trim_start_matches(SCHEDULE_OUTCOME_ERROR_PREFIX).starts_with("bounded_")
        && record.run_history.iter().any(|previous| {
            previous.run_number.checked_add(1) == Some(number)
                && previous.status == OccurrenceStatus::Failed
                && previous.summary.as_deref() == Some(text)
        })
    {
        record.status = ScheduleStatus::Paused;
        record.next_run_at_ms = None;
        record.last_outcome = Some("replan_required".into());
        return;
    }
    let Some(context) = record.compute.as_mut() else {
        return;
    };
    if record.category == ScheduleCategory::ModelCalibration
        || record.core_id.is_some()
        || record.route == RunRoute::Backlog
        || record
            .provider
            .as_deref()
            .is_some_and(|p| !p.eq_ignore_ascii_case("auto"))
        || record
            .stall
            .as_ref()
            .is_some_and(|state| number <= state.through_run)
    {
        return;
    }
    let signature = match status {
        OccurrenceStatus::Succeeded => {
            context.stall_count = 0;
            None
        }
        OccurrenceStatus::Failed => {
            let Some(next) = signature(text) else { return };
            let repeated = record.stall.as_ref().and_then(|s| s.signature.as_ref()) == Some(&next);
            context.stall_count = if repeated {
                REPLAN_STALL_COUNT
            } else {
                RESCUE_STALL_COUNT
            };
            Some(next)
        }
        OccurrenceStatus::Pending | OccurrenceStatus::Skipped => return,
    };
    record.stall = Some(StallState {
        through_run: number,
        signature,
    });
}
