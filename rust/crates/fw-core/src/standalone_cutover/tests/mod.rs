use std::collections::BTreeSet;

use super::*;

mod tailscale_and_ui;

pub(super) fn ready_snapshot() -> StandaloneCutoverSnapshot {
    StandaloneCutoverSnapshot {
        schedules: DaemonSchedulesProbe {
            daemon_reachable: Some(true),
            native_scheduler_enabled: Some(true),
            legacy_t3_schedule_count: Some(5),
            native_migrated_count: Some(5),
            verified_schedule_count: Some(5),
            unmigrated_schedule_ids: Vec::new(),
            unverified_schedule_ids: Vec::new(),
        },
        providers: vec![
            ProviderAuthProbe {
                provider_id: "claude".to_string(),
                native_auth_ok: Some(true),
                auth_source_path: Some(
                    "C:/Users/example-user/.claude/.credentials.json".to_string(),
                ),
                uses_t3_userdata: Some(false),
                inspected_paths: vec!["C:/Users/example-user/.claude/settings.json".to_string()],
            },
            ProviderAuthProbe {
                provider_id: "codex".to_string(),
                native_auth_ok: Some(true),
                auth_source_path: Some("C:/Users/example-user/.codex/auth.json".to_string()),
                uses_t3_userdata: Some(false),
                inspected_paths: Vec::new(),
            },
            ProviderAuthProbe {
                provider_id: "agy".to_string(),
                native_auth_ok: Some(true),
                auth_source_path: Some(
                    "C:/Users/example-user/.fleet-watch/auth/agy.json".to_string(),
                ),
                uses_t3_userdata: Some(false),
                inspected_paths: Vec::new(),
            },
            ProviderAuthProbe {
                provider_id: "bonsai".to_string(),
                native_auth_ok: Some(true),
                auth_source_path: Some(
                    "C:/Users/example-user/.fleet-watch/providers/bonsai.json".to_string(),
                ),
                uses_t3_userdata: Some(false),
                inspected_paths: Vec::new(),
            },
        ],
        tailscale: TailscaleDispatchProbe {
            tailscale_up: Some(true),
            local_tailnet_ip: Some("100.64.0.10".to_string()),
            peers: Some(vec![TailscalePeerProbe {
                peer_id: "worker-linux".to_string(),
                required: true,
                tailscale_reachable: Some(true),
                dispatch_reachable: Some(true),
                latency_ms: Some(14),
            }]),
        },
        ui: UiConnectivityProbe {
            desktop: Some(UiClientProbe {
                connected_to_daemon: Some(true),
                still_bound_to_t3: Some(false),
                active_sessions: Some(1),
                last_heartbeat_age_secs: Some(7),
            }),
            phone: Some(UiClientProbe {
                connected_to_daemon: Some(true),
                still_bound_to_t3: Some(false),
                active_sessions: Some(1),
                last_heartbeat_age_secs: Some(19),
            }),
        },
    }
}

#[test]
fn ready_snapshot_passes_all_four_prerequisites() {
    let report = evaluate_standalone_cutover_default(&ready_snapshot());

    assert_eq!(report.schema_version, CUTOVER_SCHEMA_VERSION);
    assert_eq!(report.verdict, CutoverVerdict::Ready);
    assert!(report.can_disable_t3);
    assert!(report.is_ready());
    assert!(report.blockers.is_empty());
    assert_eq!(report.passed_check_count, 4);
    assert_eq!(report.failed_check_count, 0);
    assert_eq!(report.unknown_probe_count, 0);

    for id in [
        CheckId::DaemonSchedules,
        CheckId::ProviderAuth,
        CheckId::TailscaleDispatch,
        CheckId::UiConnectivity,
    ] {
        let check = report.check(id).expect("check present");
        assert_eq!(check.status, CheckStatus::Pass);
        assert!(check.blockers.is_empty());
    }
}

#[test]
fn completely_unread_snapshot_fails_closed_with_unknown_never_zero() {
    let report = evaluate_standalone_cutover_default(&StandaloneCutoverSnapshot::default());

    assert_eq!(report.verdict, CutoverVerdict::Unknown);
    assert!(!report.can_disable_t3);
    assert!(!report.is_ready());
    assert_eq!(report.passed_check_count, 0);
    assert_eq!(report.failed_check_count, 0);
    assert!(report.unknown_probe_count >= 12);

    let sched = report.check(CheckId::DaemonSchedules).unwrap();
    assert_eq!(sched.status, CheckStatus::Unknown);
    assert_eq!(sched.metrics["daemon_reachable"], UNKNOWN_VALUE);
    assert_eq!(sched.metrics["native_scheduler_enabled"], UNKNOWN_VALUE);
    assert_eq!(sched.metrics["legacy_t3_schedules"], UNKNOWN_VALUE);
    assert_eq!(sched.metrics["native_migrated_schedules"], UNKNOWN_VALUE);
    assert_eq!(sched.metrics["verified_schedules"], UNKNOWN_VALUE);
    assert_eq!(sched.metrics["unmigrated_schedule_ids"], UNKNOWN_VALUE);
    assert_eq!(sched.metrics["unverified_schedule_ids"], UNKNOWN_VALUE);

    let auth = report.check(CheckId::ProviderAuth).unwrap();
    assert_eq!(auth.status, CheckStatus::Unknown);
    assert_eq!(auth.metrics["verified_providers"], UNKNOWN_VALUE);
    for provider in REQUIRED_PROVIDERS {
        assert_eq!(
            auth.metrics[&format!("provider.{provider}.status")],
            UNKNOWN_VALUE
        );
        assert_eq!(
            auth.metrics[&format!("provider.{provider}.native_auth_ok")],
            UNKNOWN_VALUE
        );
        assert_eq!(
            auth.metrics[&format!("provider.{provider}.t3_independent")],
            UNKNOWN_VALUE
        );
    }

    let ts = report.check(CheckId::TailscaleDispatch).unwrap();
    assert_eq!(ts.status, CheckStatus::Unknown);
    assert_eq!(ts.metrics["tailscale_up"], UNKNOWN_VALUE);
    assert_eq!(ts.metrics["total_peers"], UNKNOWN_VALUE);
    assert_eq!(ts.metrics["reachable_peers"], UNKNOWN_VALUE);

    let ui = report.check(CheckId::UiConnectivity).unwrap();
    assert_eq!(ui.status, CheckStatus::Unknown);
    assert_eq!(ui.metrics["desktop.active_sessions"], UNKNOWN_VALUE);
    assert_eq!(ui.metrics["phone.active_sessions"], UNKNOWN_VALUE);
    assert_eq!(ui.metrics["desktop.last_heartbeat_age_secs"], UNKNOWN_VALUE);
    assert_eq!(ui.metrics["phone.last_heartbeat_age_secs"], UNKNOWN_VALUE);
}

#[test]
fn explicit_zero_schedules_passes_when_genuinely_probed() {
    let mut snap = ready_snapshot();
    snap.schedules.legacy_t3_schedule_count = Some(0);
    snap.schedules.native_migrated_count = Some(0);
    snap.schedules.verified_schedule_count = Some(0);

    let report = evaluate_standalone_cutover_default(&snap);
    assert!(report.is_ready());
    let sched = report.check(CheckId::DaemonSchedules).unwrap();
    assert_eq!(sched.metrics["legacy_t3_schedules"], "0");
    assert_eq!(sched.metrics["native_migrated_schedules"], "0");
    assert_eq!(sched.metrics["verified_schedules"], "0");
    assert_eq!(sched.metrics["unmigrated_schedule_ids"], "0");
    assert_eq!(sched.metrics["unverified_schedule_ids"], "0");
}

#[test]
fn schedule_migration_gaps_and_inconsistent_counts_block_cutover() {
    let mut snap = ready_snapshot();
    snap.schedules.legacy_t3_schedule_count = Some(5);
    snap.schedules.native_migrated_count = Some(3);
    snap.schedules.verified_schedule_count = Some(4);
    snap.schedules.unmigrated_schedule_ids = vec!["hourly-pulse".to_string()];
    snap.schedules.unverified_schedule_ids = vec!["nightly-digest".to_string()];

    let report = evaluate_standalone_cutover_default(&snap);
    assert_eq!(report.verdict, CutoverVerdict::Blocked);
    assert!(!report.can_disable_t3);

    let codes: BTreeSet<&str> = report
        .blockers_for(CheckId::DaemonSchedules)
        .into_iter()
        .map(|b| b.code)
        .collect();
    assert!(codes.contains("schedules_not_fully_migrated"));
    assert!(codes.contains("verified_exceeds_migrated"));
    assert!(codes.contains("schedules_not_fully_verified"));
    assert!(codes.contains("unmigrated_schedules_remaining"));
    assert!(codes.contains("unverified_schedules_remaining"));
}

#[test]
fn detects_t3_userdata_across_windows_posix_case_and_traversal_paths() {
    assert!(references_t3_userdata(
        r"C:\Users\example-user\.t3\userdata\providers\antigravity\auth.json"
    ));
    assert!(references_t3_userdata(
        "~/.t3/userdata/providers/claude/token.json"
    ));
    assert!(references_t3_userdata("/home/example-user/.T3/UserData/codex"));
    assert!(references_t3_userdata(
        r"C:/Users/example-user/.t3/tmp/../userdata/agy.json"
    ));
    assert!(references_t3_userdata(
        r"C:/Users/example-user/.t3/userdata/../escape.json"
    ));
    assert!(references_t3_userdata(r"\\?\C:\Users\example-user\.t3\userdata"));
    assert!(references_t3_userdata(r"C:.t3\userdata\auth.json"));
    assert!(references_t3_userdata(".t3/userdata"));

    assert!(!references_t3_userdata(
        r"C:\Users\example-user\.claude\.credentials.json"
    ));
    assert!(!references_t3_userdata("C:/Users/example-user/.codex/auth.json"));
    assert!(!references_t3_userdata(
        "C:/Users/example-user/.fleet-watch/providers/bonsai.json"
    ));
    assert!(!references_t3_userdata("C:/Users/example-user/my.t3/userdata/a"));
    assert!(!references_t3_userdata(
        "C:/Users/example-user/.t3/userdata-backup/a"
    ));
    assert!(!references_t3_userdata("C:/Users/example-user/.t3/bin/cli"));
}
