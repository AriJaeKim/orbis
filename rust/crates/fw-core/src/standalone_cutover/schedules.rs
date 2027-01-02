use std::collections::BTreeMap;

use super::validation::{
    blocker, format_optional_bool, format_optional_usize, join_btree_set, partition_schedule_ids,
    status_from_blockers,
};
use super::{
    BlockerKind, CheckId, CheckReport, CheckStatus, CutoverBlocker, DaemonSchedulesProbe,
    UNKNOWN_VALUE,
};

pub(super) fn evaluate_daemon_schedules(probe: &DaemonSchedulesProbe) -> CheckReport {
    let mut blockers = Vec::new();
    let mut metrics = BTreeMap::new();

    metrics.insert(
        "daemon_reachable".to_string(),
        format_optional_bool(probe.daemon_reachable).to_string(),
    );
    metrics.insert(
        "native_scheduler_enabled".to_string(),
        format_optional_bool(probe.native_scheduler_enabled).to_string(),
    );
    metrics.insert(
        "legacy_t3_schedules".to_string(),
        format_optional_usize(probe.legacy_t3_schedule_count),
    );
    metrics.insert(
        "native_migrated_schedules".to_string(),
        format_optional_usize(probe.native_migrated_count),
    );
    metrics.insert(
        "verified_schedules".to_string(),
        format_optional_usize(probe.verified_schedule_count),
    );

    match probe.daemon_reachable {
        Some(true) => {}
        Some(false) => blockers.push(blocker(
            CheckId::DaemonSchedules,
            "daemon_unreachable",
            BlockerKind::FailedCheck,
            None,
            "fw-daemon is unreachable; native schedules cannot be verified".to_string(),
        )),
        None => blockers.push(blocker(
            CheckId::DaemonSchedules,
            "daemon_reachable_unknown",
            BlockerKind::UnknownProbe,
            None,
            "fw-daemon reachability probe is unknown".to_string(),
        )),
    }

    match probe.native_scheduler_enabled {
        Some(true) => {}
        Some(false) => blockers.push(blocker(
            CheckId::DaemonSchedules,
            "native_scheduler_disabled",
            BlockerKind::FailedCheck,
            None,
            "fw-daemon native scheduler is disabled".to_string(),
        )),
        None => blockers.push(blocker(
            CheckId::DaemonSchedules,
            "native_scheduler_enabled_unknown",
            BlockerKind::UnknownProbe,
            None,
            "fw-daemon native scheduler enabled state is unknown".to_string(),
        )),
    }

    check_schedule_counts(probe, &mut blockers);
    check_remaining_schedule_ids(probe, &mut metrics, &mut blockers);

    let status = status_from_blockers(&blockers);
    let summary = match status {
        CheckStatus::Pass => format!(
            "fw-daemon native scheduler active; {}/{} schedules migrated and verified",
            format_optional_usize(probe.verified_schedule_count),
            format_optional_usize(probe.legacy_t3_schedule_count),
        ),
        CheckStatus::Fail => format!(
            "fw-daemon schedule migration blocked ({} blocker(s))",
            blockers.len()
        ),
        CheckStatus::Unknown => format!(
            "fw-daemon schedule migration status unknown ({} unread probe(s))",
            blockers.len()
        ),
    };

    CheckReport {
        id: CheckId::DaemonSchedules,
        status,
        summary,
        metrics,
        blockers,
    }
}

fn check_schedule_counts(probe: &DaemonSchedulesProbe, blockers: &mut Vec<CutoverBlocker>) {
    if probe.legacy_t3_schedule_count.is_none() {
        blockers.push(blocker(
            CheckId::DaemonSchedules,
            "legacy_schedule_count_unknown",
            BlockerKind::UnknownProbe,
            None,
            "legacy T3 schedule count probe is unknown".to_string(),
        ));
    }
    if probe.native_migrated_count.is_none() {
        blockers.push(blocker(
            CheckId::DaemonSchedules,
            "native_migrated_count_unknown",
            BlockerKind::UnknownProbe,
            None,
            "native migrated schedule count probe is unknown".to_string(),
        ));
    }
    if probe.verified_schedule_count.is_none() {
        blockers.push(blocker(
            CheckId::DaemonSchedules,
            "verified_schedule_count_unknown",
            BlockerKind::UnknownProbe,
            None,
            "verified native schedule count probe is unknown".to_string(),
        ));
    }

    if let (Some(legacy), Some(migrated)) =
        (probe.legacy_t3_schedule_count, probe.native_migrated_count)
        && migrated < legacy
    {
        blockers.push(blocker(
            CheckId::DaemonSchedules,
            "schedules_not_fully_migrated",
            BlockerKind::FailedCheck,
            None,
            format!("only {migrated} of {legacy} legacy T3 schedules are migrated into fw-daemon"),
        ));
    }

    if let (Some(migrated), Some(verified)) =
        (probe.native_migrated_count, probe.verified_schedule_count)
        && verified > migrated
    {
        blockers.push(blocker(
            CheckId::DaemonSchedules,
            "verified_exceeds_migrated",
            BlockerKind::InvalidInput,
            None,
            format!(
                "inconsistent schedule telemetry: verified_schedules ({verified}) exceeds native_migrated_schedules ({migrated})"
            ),
        ));
    }

    if let (Some(legacy), Some(verified)) =
        (probe.legacy_t3_schedule_count, probe.verified_schedule_count)
        && verified < legacy
    {
        blockers.push(blocker(
            CheckId::DaemonSchedules,
            "schedules_not_fully_verified",
            BlockerKind::FailedCheck,
            None,
            format!("only {verified} of {legacy} migrated schedules are verified in fw-daemon"),
        ));
    }
}

fn check_remaining_schedule_ids(
    probe: &DaemonSchedulesProbe,
    metrics: &mut BTreeMap<String, String>,
    blockers: &mut Vec<CutoverBlocker>,
) {
    let (unmigrated_valid, unmigrated_invalid) =
        partition_schedule_ids(&probe.unmigrated_schedule_ids);
    if unmigrated_invalid > 0 {
        blockers.push(blocker(
            CheckId::DaemonSchedules,
            "invalid_unmigrated_schedule_id",
            BlockerKind::InvalidInput,
            None,
            format!(
                "unmigrated_schedule_ids contains {unmigrated_invalid} empty or control-char entries"
            ),
        ));
    }
    if !unmigrated_valid.is_empty() {
        let joined = join_btree_set(&unmigrated_valid);
        blockers.push(blocker(
            CheckId::DaemonSchedules,
            "unmigrated_schedules_remaining",
            BlockerKind::FailedCheck,
            None,
            format!("legacy T3 schedules still unmigrated: {joined}"),
        ));
    }

    let (unverified_valid, unverified_invalid) =
        partition_schedule_ids(&probe.unverified_schedule_ids);
    if unverified_invalid > 0 {
        blockers.push(blocker(
            CheckId::DaemonSchedules,
            "invalid_unverified_schedule_id",
            BlockerKind::InvalidInput,
            None,
            format!(
                "unverified_schedule_ids contains {unverified_invalid} empty or control-char entries"
            ),
        ));
    }
    if !unverified_valid.is_empty() {
        let joined = join_btree_set(&unverified_valid);
        blockers.push(blocker(
            CheckId::DaemonSchedules,
            "unverified_schedules_remaining",
            BlockerKind::FailedCheck,
            None,
            format!("native fw-daemon schedules still unverified: {joined}"),
        ));
    }

    let unmigrated_metric = if !probe.unmigrated_schedule_ids.is_empty() {
        probe.unmigrated_schedule_ids.len().to_string()
    } else if probe.legacy_t3_schedule_count.is_some() && probe.native_migrated_count.is_some() {
        "0".to_string()
    } else {
        UNKNOWN_VALUE.to_string()
    };
    metrics.insert("unmigrated_schedule_ids".to_string(), unmigrated_metric);

    let unverified_metric = if !probe.unverified_schedule_ids.is_empty() {
        probe.unverified_schedule_ids.len().to_string()
    } else if probe.verified_schedule_count.is_some() {
        "0".to_string()
    } else {
        UNKNOWN_VALUE.to_string()
    };
    metrics.insert("unverified_schedule_ids".to_string(), unverified_metric);
}
