use super::*;
use super::report::push_json_string;
use serde_json::Value;

fn healthy_probe() -> HeadlessDoctorProbe {
    HeadlessDoctorProbe {
        daemon_rss_bytes: Some(11 * BYTES_PER_MB + 512 * 1024),
        idle_cpu_pct: Some(0.4),
        tailscale_serve: TailscaleServeProbe::Active {
            endpoint: Some("https://fw-host.example.org".to_owned()),
        },
        connected_providers: Some(vec!["codex".to_owned(), "claude".to_owned()]),
        schedule_store: ScheduleStoreProbe::Intact { job_count: Some(3) },
        rag_index: RagIndexProbe {
            size_bytes: Some(4 * BYTES_PER_MB),
            file_count: Some(42),
            chunk_count: Some(310),
        },
    }
}

#[test]
fn default_probe_reports_unknown_for_every_unread_metric_never_zero() {
    let report = HeadlessDoctorReport::evaluate(&HeadlessDoctorProbe::default());

    assert_eq!(report.schema, SCHEMA_VERSION);
    assert_eq!(report.overall, OverallHealth::Unknown);
    assert!(!report.is_healthy());
    assert!(!report.has_failures());
    assert!(report.has_unknowns());
    assert_eq!(
        report.summary,
        ReportSummary {
            pass: 0,
            warn: 0,
            fail: 0,
            unknown: 6,
        }
    );
    assert_eq!(report.checks.len(), 6);
    for check in &report.checks {
        assert_eq!(check.status, CheckStatus::Unknown);
        assert_eq!(check.observed, "unknown");
    }

    let json_text = report.render_json();
    let parsed: Value = serde_json::from_str(&json_text).expect("valid JSON");
    assert_eq!(parsed["schema"], SCHEMA_VERSION);
    assert_eq!(parsed["overall"], "unknown");
    assert_eq!(parsed["summary"]["unknown"], 6);
    assert_eq!(parsed["metrics"]["daemon_rss_bytes"], "unknown");
    assert_eq!(parsed["metrics"]["daemon_rss_mb"], "unknown");
    assert_eq!(parsed["metrics"]["idle_cpu_pct"], "unknown");
    assert_eq!(parsed["metrics"]["tailscale_serve"]["state"], "unknown");
    assert_eq!(parsed["metrics"]["connected_providers"]["count"], "unknown");
    assert_eq!(
        parsed["metrics"]["connected_providers"]["providers"],
        "unknown"
    );
    assert_eq!(parsed["metrics"]["schedule_store"]["state"], "unknown");
    assert_eq!(parsed["metrics"]["schedule_store"]["job_count"], "unknown");
    assert_eq!(parsed["metrics"]["rag_index"]["size_bytes"], "unknown");
    assert_eq!(parsed["metrics"]["rag_index"]["file_count"], "unknown");
    assert_eq!(parsed["metrics"]["rag_index"]["chunk_count"], "unknown");

    let table = report.render_table();
    assert!(table.contains("Overall: UNKNOWN (0 pass, 0 warn, 0 fail, 6 unknown)"));
    assert!(table.contains("fw-daemon RSS"));
    assert!(table.contains("UNKNOWN"));
    assert!(!table.contains("0.00 MB"));
    assert!(!table.contains("0.00%"));
}

#[test]
fn healthy_probe_passes_all_checks_and_renders_deterministic_table_and_json() {
    let report = HeadlessDoctorReport::evaluate(&healthy_probe());

    assert_eq!(report.overall, OverallHealth::Healthy);
    assert!(report.is_healthy());
    assert!(!report.has_failures());
    assert!(!report.has_unknowns());
    assert_eq!(report.summary.pass, 6);
    assert_eq!(
        report.metrics.connected_providers.as_deref(),
        Some(&["claude".to_owned(), "codex".to_owned()][..])
    );

    let table = report.render_table();
    assert_eq!(format!("{report}"), table);
    assert!(table.contains("Fleet Watch Headless Doctor (fleet-watch.headless-doctor/1)"));
    assert!(table.contains("Overall: HEALTHY (6 pass, 0 warn, 0 fail, 0 unknown)"));
    assert!(table.contains("11.50 MB"));
    assert!(table.contains("<= 15.00 MB"));
    assert!(table.contains("0.40%"));
    assert!(table.contains("<= 1.00%"));
    assert!(table.contains("active (https://fw-host.example.org)"));
    assert!(table.contains("2 (claude, codex)"));
    assert!(table.contains("intact (3 jobs)"));
    assert!(table.contains("4.00 MB (files: 42, chunks: 310)"));
    for line in table.lines() {
        assert!(
            !line.ends_with(' '),
            "trailing whitespace in line: {line:?}"
        );
    }

    let parsed: Value = serde_json::from_str(&report.render_json()).expect("valid JSON");
    assert_eq!(parsed["overall"], "healthy");
    assert_eq!(
        parsed["metrics"]["daemon_rss_bytes"],
        11 * BYTES_PER_MB + 512 * 1024
    );
    assert_eq!(parsed["metrics"]["daemon_rss_mb"], 11.5);
    assert_eq!(parsed["metrics"]["idle_cpu_pct"], 0.4);
    assert_eq!(parsed["metrics"]["tailscale_serve"]["state"], "active");
    assert_eq!(
        parsed["metrics"]["tailscale_serve"]["endpoint"],
        "https://fw-host.example.org"
    );
    assert_eq!(parsed["metrics"]["connected_providers"]["count"], 2);
    assert_eq!(
        parsed["metrics"]["connected_providers"]["providers"],
        serde_json::json!(["claude", "codex"])
    );
    assert_eq!(parsed["metrics"]["schedule_store"]["state"], "intact");
    assert_eq!(parsed["metrics"]["schedule_store"]["job_count"], 3);
    assert_eq!(
        parsed["metrics"]["rag_index"]["size_bytes"],
        4 * BYTES_PER_MB
    );
    assert_eq!(parsed["metrics"]["rag_index"]["file_count"], 42);
    assert_eq!(parsed["metrics"]["rag_index"]["chunk_count"], 310);
    assert_eq!(parsed["checks"].as_array().map(Vec::len), Some(6));
}

#[test]
fn rss_and_idle_cpu_target_boundaries_are_exact() {
    let mut probe = healthy_probe();
    probe.daemon_rss_bytes = Some(SMART_GLASSES_RSS_TARGET_BYTES);
    probe.idle_cpu_pct = Some(IDLE_CPU_TARGET_PCT);
    let at_limit = HeadlessDoctorReport::evaluate(&probe);
    assert_eq!(
        at_limit.check(CheckId::DaemonRss).map(|c| c.status),
        Some(CheckStatus::Pass)
    );
    assert_eq!(
        at_limit.check(CheckId::IdleCpu).map(|c| c.status),
        Some(CheckStatus::Pass)
    );
    assert_eq!(at_limit.overall, OverallHealth::Healthy);

    probe.daemon_rss_bytes = Some(SMART_GLASSES_RSS_TARGET_BYTES + 1);
    probe.idle_cpu_pct = Some(1.004);
    let over_limit = HeadlessDoctorReport::evaluate(&probe);
    let rss = over_limit.check(CheckId::DaemonRss).expect("rss check");
    let cpu = over_limit.check(CheckId::IdleCpu).expect("cpu check");
    assert_eq!(rss.status, CheckStatus::Fail);
    assert!(rss.detail.contains("by 1 B"));
    assert_eq!(cpu.status, CheckStatus::Fail);
    assert_eq!(cpu.observed, "1.0040%");
    assert_eq!(over_limit.overall, OverallHealth::Unhealthy);
    assert!(over_limit.has_failures());
}

#[test]
fn non_finite_and_negative_idle_cpu_normalize_to_unknown_not_zero() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.01] {
        let mut probe = healthy_probe();
        probe.idle_cpu_pct = Some(bad);
        let report = HeadlessDoctorReport::evaluate(&probe);
        let cpu = report.check(CheckId::IdleCpu).expect("cpu check");
        assert_eq!(cpu.status, CheckStatus::Unknown);
        assert_eq!(cpu.observed, "unknown");
        assert_eq!(report.metrics.idle_cpu_pct, None);
        assert_eq!(report.overall, OverallHealth::Degraded);

        let parsed: Value = serde_json::from_str(&report.render_json()).expect("valid JSON");
        assert_eq!(parsed["metrics"]["idle_cpu_pct"], "unknown");
    }

    let mut neg_zero = healthy_probe();
    neg_zero.idle_cpu_pct = Some(-0.0);
    let report = HeadlessDoctorReport::evaluate(&neg_zero);
    assert_eq!(report.metrics.idle_cpu_pct, Some(0.0));
    assert_eq!(
        report.check(CheckId::IdleCpu).map(|c| c.status),
        Some(CheckStatus::Pass)
    );
    let parsed: Value = serde_json::from_str(&report.render_json()).expect("valid JSON");
    assert_eq!(parsed["metrics"]["idle_cpu_pct"], 0.0);
}

#[test]
fn explicit_zero_observations_remain_distinct_from_unknown() {
    let probe = HeadlessDoctorProbe {
        daemon_rss_bytes: Some(0),
        idle_cpu_pct: Some(0.0),
        tailscale_serve: TailscaleServeProbe::Disabled,
        connected_providers: Some(Vec::new()),
        schedule_store: ScheduleStoreProbe::Intact { job_count: Some(0) },
        rag_index: RagIndexProbe {
            size_bytes: Some(0),
            file_count: Some(0),
            chunk_count: Some(0),
        },
    };
    let report = HeadlessDoctorReport::evaluate(&probe);
    assert_eq!(report.overall, OverallHealth::Degraded);
    assert_eq!(report.summary.unknown, 0);
    assert_eq!(report.summary.warn, 2);
    assert_eq!(report.summary.pass, 4);

    let providers = report
        .check(CheckId::ConnectedProviders)
        .expect("providers check");
    assert_eq!(providers.status, CheckStatus::Warn);
    assert_eq!(providers.observed, "0");

    let rag = report.check(CheckId::RagIndex).expect("rag check");
    assert_eq!(rag.status, CheckStatus::Pass);
    assert_eq!(rag.observed, "0 B (files: 0, chunks: 0)");

    let parsed: Value = serde_json::from_str(&report.render_json()).expect("valid JSON");
    assert_eq!(parsed["metrics"]["connected_providers"]["count"], 0);
    assert_eq!(
        parsed["metrics"]["connected_providers"]["providers"],
        serde_json::json!([])
    );
    assert_eq!(parsed["metrics"]["schedule_store"]["job_count"], 0);
    assert_eq!(parsed["metrics"]["rag_index"]["size_bytes"], 0);
    assert_eq!(parsed["metrics"]["rag_index"]["file_count"], 0);
    assert_eq!(parsed["metrics"]["rag_index"]["chunk_count"], 0);
}

#[test]
fn partial_rag_and_schedule_probes_mark_missing_subfields_unknown() {
    let mut probe = healthy_probe();
    probe.schedule_store = ScheduleStoreProbe::Intact { job_count: None };
    probe.rag_index = RagIndexProbe {
        size_bytes: None,
        file_count: Some(12),
        chunk_count: None,
    };

    let report = HeadlessDoctorReport::evaluate(&probe);
    assert_eq!(report.overall, OverallHealth::Degraded);
    let sched = report
        .check(CheckId::ScheduleStore)
        .expect("schedule check");
    assert_eq!(sched.status, CheckStatus::Pass);
    assert_eq!(sched.observed, "intact (jobs: unknown)");

    let rag = report.check(CheckId::RagIndex).expect("rag check");
    assert_eq!(rag.status, CheckStatus::Unknown);
    assert_eq!(rag.observed, "unknown (files: 12, chunks: unknown)");

    let parsed: Value = serde_json::from_str(&report.render_json()).expect("valid JSON");
    assert_eq!(parsed["metrics"]["schedule_store"]["job_count"], "unknown");
    assert_eq!(parsed["metrics"]["rag_index"]["size_bytes"], "unknown");
    assert_eq!(parsed["metrics"]["rag_index"]["file_count"], 12);
    assert_eq!(parsed["metrics"]["rag_index"]["chunk_count"], "unknown");
}

#[test]
fn corrupt_schedule_store_and_unreachable_tailscale_fail_with_sanitized_json() {
    let mut probe = healthy_probe();
    probe.tailscale_serve = TailscaleServeProbe::Unreachable {
        reason: Some("dial \"tailscaled\"\nfailed\t\\err\x07".to_owned()),
    };
    probe.schedule_store = ScheduleStoreProbe::Corrupt {
        reason: Some("bad checksum\r\nin schedules.json".to_owned()),
    };

    let report = HeadlessDoctorReport::evaluate(&probe);
    assert_eq!(report.overall, OverallHealth::Unhealthy);
    assert_eq!(report.summary.fail, 2);

    let ts = report
        .check(CheckId::TailscaleServe)
        .expect("tailscale check");
    assert_eq!(ts.status, CheckStatus::Fail);
    assert!(!ts.detail.contains('\n'));
    assert!(!ts.detail.contains('\x07'));

    let sched = report
        .check(CheckId::ScheduleStore)
        .expect("schedule check");
    assert_eq!(sched.status, CheckStatus::Fail);
    assert!(!sched.detail.contains('\r'));

    let parsed: Value = serde_json::from_str(&report.render_json()).expect("valid JSON");
    assert_eq!(parsed["overall"], "unhealthy");
    assert_eq!(parsed["metrics"]["tailscale_serve"]["state"], "unreachable");
    assert_eq!(
        parsed["metrics"]["tailscale_serve"]["reason"],
        "dial \"tailscaled\" failed \\err"
    );
    assert_eq!(parsed["metrics"]["schedule_store"]["state"], "corrupt");
    assert_eq!(parsed["metrics"]["schedule_store"]["job_count"], "unknown");
    assert_eq!(
        parsed["metrics"]["schedule_store"]["reason"],
        "bad checksum in schedules.json"
    );
}

#[test]
fn providers_are_trimmed_deduplicated_sorted_and_capped_in_table_preview() {
    let mut probe = healthy_probe();
    probe.connected_providers = Some(vec![
        "  gemini ".to_owned(),
        "claude".to_owned(),
        " ".to_owned(),
        "codex".to_owned(),
        "claude".to_owned(),
        "antigravity".to_owned(),
        "zai".to_owned(),
    ]);

    let report = HeadlessDoctorReport::evaluate(&probe);
    assert_eq!(
        report.metrics.connected_providers.as_deref(),
        Some(
            &[
                "antigravity".to_owned(),
                "claude".to_owned(),
                "codex".to_owned(),
                "gemini".to_owned(),
                "zai".to_owned(),
            ][..]
        )
    );
    let check = report
        .check(CheckId::ConnectedProviders)
        .expect("providers check");
    assert_eq!(check.status, CheckStatus::Pass);
    assert_eq!(
        check.observed,
        "5 (antigravity, claude, codex, gemini, +1 more)"
    );

    let parsed: Value = serde_json::from_str(&report.render_json()).expect("valid JSON");
    assert_eq!(parsed["metrics"]["connected_providers"]["count"], 5);
    assert_eq!(
        parsed["metrics"]["connected_providers"]["providers"],
        serde_json::json!(["antigravity", "claude", "codex", "gemini", "zai"])
    );
}

#[test]
fn custom_targets_and_invalid_target_fallbacks_work() {
    let probe = healthy_probe();
    let report = HeadlessDoctorReport::evaluate_with_targets(
        &probe,
        HeadlessDoctorTargets {
            rss_target_bytes: 0,
            idle_cpu_target_pct: f64::NAN,
            rag_index_max_bytes: Some(2 * BYTES_PER_MB),
        },
    );

    assert_eq!(
        report.targets.rss_target_bytes,
        SMART_GLASSES_RSS_TARGET_BYTES
    );
    assert_eq!(report.targets.idle_cpu_target_pct, IDLE_CPU_TARGET_PCT);
    assert_eq!(report.targets.rag_index_max_bytes, Some(2 * BYTES_PER_MB));

    let rag = report.check(CheckId::RagIndex).expect("rag check");
    assert_eq!(rag.status, CheckStatus::Warn);
    assert!(rag.detail.contains("by 2.00 MB"));
    assert_eq!(report.overall, OverallHealth::Degraded);

    let parsed: Value = serde_json::from_str(&report.render_json()).expect("valid JSON");
    assert_eq!(
        parsed["targets"]["daemon_rss_bytes"],
        SMART_GLASSES_RSS_TARGET_BYTES
    );
    assert_eq!(parsed["targets"]["idle_cpu_pct"], 1.0);
    assert_eq!(parsed["targets"]["rag_index_max_bytes"], 2 * BYTES_PER_MB);
}

#[test]
fn missing_schedule_store_active_tailscale_without_endpoint_and_rag_within_budget() {
    let probe = HeadlessDoctorProbe {
        daemon_rss_bytes: Some(8 * BYTES_PER_MB),
        idle_cpu_pct: Some(0.25),
        tailscale_serve: TailscaleServeProbe::Active {
            endpoint: Some("  \t\n ".to_owned()),
        },
        connected_providers: Some(vec!["claude".to_owned()]),
        schedule_store: ScheduleStoreProbe::Missing,
        rag_index: RagIndexProbe {
            size_bytes: Some(512 * 1024),
            file_count: None,
            chunk_count: None,
        },
    };

    let report = HeadlessDoctorReport::evaluate_with_targets(
        &probe,
        HeadlessDoctorTargets {
            rag_index_max_bytes: Some(2 * BYTES_PER_MB),
            ..HeadlessDoctorTargets::default()
        },
    );
    assert_eq!(report.overall, OverallHealth::Degraded);
    assert_eq!(report.summary.pass, 5);
    assert_eq!(report.summary.warn, 1);

    let ts = report
        .check(CheckId::TailscaleServe)
        .expect("tailscale check");
    assert_eq!(ts.status, CheckStatus::Pass);
    assert_eq!(ts.observed, "active");

    let sched = report
        .check(CheckId::ScheduleStore)
        .expect("schedule check");
    assert_eq!(sched.status, CheckStatus::Warn);
    assert_eq!(sched.observed, "missing");

    let rag = report.check(CheckId::RagIndex).expect("rag check");
    assert_eq!(rag.status, CheckStatus::Pass);
    assert_eq!(rag.observed, "512.00 KB");
    assert_eq!(rag.target, "<= 2.00 MB");

    let parsed: Value = serde_json::from_str(&report.render_json()).expect("valid JSON");
    assert_eq!(parsed["metrics"]["tailscale_serve"]["state"], "active");
    assert_eq!(parsed["metrics"]["tailscale_serve"]["endpoint"], "unknown");
    assert_eq!(parsed["metrics"]["schedule_store"]["state"], "missing");
    assert_eq!(parsed["metrics"]["schedule_store"]["job_count"], "unknown");
    assert_eq!(parsed["metrics"]["rag_index"]["size_bytes"], 512 * 1024);
    assert_eq!(parsed["metrics"]["rag_index"]["file_count"], "unknown");
    assert_eq!(parsed["metrics"]["rag_index"]["chunk_count"], "unknown");
}

#[test]
fn json_string_escaper_roundtrips_control_chars_and_unicode() {
    let raw = "a\"b\\c\u{0000}\u{0008}\u{000C}\n\r\t\u{001b}[31m日本語";
    let mut encoded = String::new();
    push_json_string(&mut encoded, raw);
    let decoded: String = serde_json::from_str(&encoded).expect("valid JSON string");
    assert_eq!(decoded, raw);
}
