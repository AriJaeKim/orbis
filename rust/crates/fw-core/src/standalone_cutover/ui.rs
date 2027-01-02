use std::collections::BTreeMap;

use super::validation::{
    blocker, format_optional_bool, format_optional_u64, format_optional_usize, status_from_blockers,
};
use super::{
    BlockerKind, CheckId, CheckReport, CheckStatus, CutoverBlocker, CutoverPolicy, UiClientProbe,
    UiConnectivityProbe, UNKNOWN_VALUE,
};

pub(super) fn evaluate_ui_connectivity(
    probe: &UiConnectivityProbe,
    policy: &CutoverPolicy,
) -> CheckReport {
    let mut blockers = Vec::new();
    let mut metrics = BTreeMap::new();

    if !policy.require_desktop_ui && !policy.require_phone_ui {
        blockers.push(blocker(
            CheckId::UiConnectivity,
            "no_required_ui_surface",
            BlockerKind::InvalidInput,
            None,
            "cutover policy must require at least one UI surface (desktop or phone)".to_string(),
        ));
    }

    evaluate_ui_surface(
        "desktop",
        policy.require_desktop_ui,
        probe.desktop.as_ref(),
        policy.max_ui_heartbeat_age_secs,
        &mut metrics,
        &mut blockers,
    );
    evaluate_ui_surface(
        "phone",
        policy.require_phone_ui,
        probe.phone.as_ref(),
        policy.max_ui_heartbeat_age_secs,
        &mut metrics,
        &mut blockers,
    );

    let status = status_from_blockers(&blockers);
    let summary = match status {
        CheckStatus::Pass => {
            "required desktop/phone UI surfaces connected to fw-daemon and detached from T3 Code"
                .to_string()
        }
        CheckStatus::Fail => format!(
            "desktop/phone UI connectivity blocked ({} blocker(s))",
            blockers.len()
        ),
        CheckStatus::Unknown => format!(
            "desktop/phone UI connectivity status unknown ({} unread probe(s))",
            blockers.len()
        ),
    };

    CheckReport {
        id: CheckId::UiConnectivity,
        status,
        summary,
        metrics,
        blockers,
    }
}

fn evaluate_ui_surface(
    surface: &'static str,
    required: bool,
    probe: Option<&UiClientProbe>,
    max_heartbeat_age_secs: Option<u64>,
    metrics: &mut BTreeMap<String, String>,
    blockers: &mut Vec<CutoverBlocker>,
) {
    let Some(client) = probe else {
        metrics.insert(
            format!("{surface}.connected_to_daemon"),
            UNKNOWN_VALUE.to_string(),
        );
        metrics.insert(
            format!("{surface}.still_bound_to_t3"),
            UNKNOWN_VALUE.to_string(),
        );
        metrics.insert(
            format!("{surface}.active_sessions"),
            UNKNOWN_VALUE.to_string(),
        );
        metrics.insert(
            format!("{surface}.last_heartbeat_age_secs"),
            UNKNOWN_VALUE.to_string(),
        );
        if required {
            metrics.insert(
                format!("{surface}.status"),
                CheckStatus::Unknown.as_str().to_string(),
            );
            blockers.push(blocker(
                CheckId::UiConnectivity,
                "ui_probe_unknown",
                BlockerKind::UnknownProbe,
                Some(surface.to_string()),
                format!("{surface} UI connectivity probe is unknown (not collected)"),
            ));
        } else {
            metrics.insert(format!("{surface}.status"), "not_required".to_string());
        }
        return;
    };

    metrics.insert(
        format!("{surface}.connected_to_daemon"),
        format_optional_bool(client.connected_to_daemon).to_string(),
    );
    metrics.insert(
        format!("{surface}.still_bound_to_t3"),
        format_optional_bool(client.still_bound_to_t3).to_string(),
    );
    metrics.insert(
        format!("{surface}.active_sessions"),
        format_optional_usize(client.active_sessions),
    );
    metrics.insert(
        format!("{surface}.last_heartbeat_age_secs"),
        format_optional_u64(client.last_heartbeat_age_secs),
    );

    let mut surface_blockers = Vec::new();

    if client.still_bound_to_t3 == Some(true) {
        surface_blockers.push(blocker(
            CheckId::UiConnectivity,
            "ui_still_bound_to_t3",
            BlockerKind::FailedCheck,
            Some(surface.to_string()),
            format!("{surface} UI is still bound to T3 Code instead of standalone fw-daemon"),
        ));
    }

    if !required {
        let surface_status = if surface_blockers.is_empty() {
            "not_required"
        } else {
            CheckStatus::Fail.as_str()
        };
        metrics.insert(format!("{surface}.status"), surface_status.to_string());
        blockers.extend(surface_blockers);
        return;
    }

    match client.connected_to_daemon {
        Some(true) => {}
        Some(false) => surface_blockers.push(blocker(
            CheckId::UiConnectivity,
            "ui_not_connected_to_daemon",
            BlockerKind::FailedCheck,
            Some(surface.to_string()),
            format!("{surface} UI is not connected to fw-daemon"),
        )),
        None => surface_blockers.push(blocker(
            CheckId::UiConnectivity,
            "ui_connection_unknown",
            BlockerKind::UnknownProbe,
            Some(surface.to_string()),
            format!("{surface} UI connection to fw-daemon is unknown"),
        )),
    }

    if client.still_bound_to_t3.is_none() {
        surface_blockers.push(blocker(
            CheckId::UiConnectivity,
            "ui_t3_detachment_unknown",
            BlockerKind::UnknownProbe,
            Some(surface.to_string()),
            format!("{surface} UI T3 detachment status is unknown"),
        ));
    }

    match client.active_sessions {
        Some(n) if n > 0 => {}
        Some(0) => surface_blockers.push(blocker(
            CheckId::UiConnectivity,
            "ui_zero_active_sessions",
            BlockerKind::FailedCheck,
            Some(surface.to_string()),
            format!("{surface} UI reports 0 active fw-daemon sessions"),
        )),
        None => surface_blockers.push(blocker(
            CheckId::UiConnectivity,
            "ui_active_sessions_unknown",
            BlockerKind::UnknownProbe,
            Some(surface.to_string()),
            format!("{surface} UI active session count is unknown"),
        )),
        Some(_) => {}
    }

    if let Some(max_age) = max_heartbeat_age_secs {
        match client.last_heartbeat_age_secs {
            Some(age) if age <= max_age => {}
            Some(age) => surface_blockers.push(blocker(
                CheckId::UiConnectivity,
                "ui_heartbeat_stale",
                BlockerKind::FailedCheck,
                Some(surface.to_string()),
                format!("{surface} UI fw-daemon heartbeat is stale ({age}s > {max_age}s limit)"),
            )),
            None => surface_blockers.push(blocker(
                CheckId::UiConnectivity,
                "ui_heartbeat_age_unknown",
                BlockerKind::UnknownProbe,
                Some(surface.to_string()),
                format!("{surface} UI fw-daemon heartbeat age is unknown"),
            )),
        }
    }

    let surface_status = status_from_blockers(&surface_blockers);
    metrics.insert(
        format!("{surface}.status"),
        surface_status.as_str().to_string(),
    );
    blockers.extend(surface_blockers);
}
