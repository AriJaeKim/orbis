/// Probe live standalone cutover readiness on the host and evaluate it fail-closed
/// using [`fw_core::standalone_cutover::evaluate_standalone_cutover`].
#[must_use]
pub fn collect_cutover_readiness(
    snap: &Snapshot,
    paths: &StandaloneCutoverPaths,
    now: DateTime<Utc>,
) -> StandaloneCutoverResponse {
    let daemon_outcome = probe_daemon_readiness(snap, paths, now);

    let mut provider_probes = Vec::with_capacity(AUDITED_PROVIDERS.len());
    let mut provider_audits = Vec::with_capacity(AUDITED_PROVIDERS.len());
    for provider_id in AUDITED_PROVIDERS {
        let (probe, audit) = probe_provider_auth(provider_id, paths.home_dir.as_deref());
        provider_probes.push(probe);
        provider_audits.push(audit);
    }

    let schedules_outcome = audit_schedules(
        paths.schedules_path.as_deref(),
        daemon_outcome.heartbeat_fresh,
    );

    let snapshot = StandaloneCutoverSnapshot {
        schedules: schedules_outcome.probe,
        providers: provider_probes,
        tailscale: Default::default(),
        ui: daemon_outcome.ui_probe,
    };

    let policy = CutoverPolicy {
        required_providers: AUDITED_PROVIDERS
            .iter()
            .map(|provider| (*provider).to_owned())
            .collect(),
        min_reachable_peers: DEFAULT_MIN_REACHABLE_PEERS,
        require_desktop_ui: true,
        require_phone_ui: false,
        max_ui_heartbeat_age_secs: Some(DEFAULT_MAX_HEARTBEAT_AGE_SECS as u64),
    };

    let core_report = evaluate_standalone_cutover(&snapshot, &policy);

    let local_check_ids = [
        CheckId::ProviderAuth,
        CheckId::DaemonSchedules,
        CheckId::UiConnectivity,
    ];

    let mut blockers = Vec::new();
    let mut any_failed = false;
    let mut any_unknown = false;

    for check_id in local_check_ids {
        if let Some(check) = core_report.check(check_id) {
            match check.status {
                CheckStatus::Pass => {}
                CheckStatus::Fail => any_failed = true,
                CheckStatus::Unknown => any_unknown = true,
            }
            for b in &check.blockers {
                blockers.push(BlockerItem {
                    check: b.check.as_str().to_owned(),
                    code: b.code.to_owned(),
                    kind: b.kind.as_str().to_owned(),
                    subject: b.subject.as_deref().map(redact_string),
                    message: redact_string(&b.message),
                });
            }
        } else {
            any_unknown = true;
        }
    }

    if let Some(extra) = schedules_outcome.extra_blocker {
        any_failed = true;
        blockers.push(extra);
    }
    if let Some(extra) = daemon_outcome.extra_blocker {
        any_failed = true;
        blockers.push(extra);
    }

    let providers_status = core_report
        .check(CheckId::ProviderAuth)
        .map_or(CheckStatus::Unknown.as_str(), |c| c.status.as_str());

    let any_provider_unknown = provider_audits.iter().any(|p| p.t3_independent.is_none());
    let independent_count = if any_provider_unknown {
        None
    } else {
        Some(
            provider_audits
                .iter()
                .filter(|p| p.t3_independent == Some(true))
                .count(),
        )
    };

    let verdict = if any_failed {
        CutoverVerdict::Blocked
    } else if any_unknown || !blockers.is_empty() {
        CutoverVerdict::Unknown
    } else {
        CutoverVerdict::Ready
    };

    let ready = verdict.can_disable_t3() && blockers.is_empty();

    StandaloneCutoverResponse {
        schema_version: SCHEMA_VERSION,
        ready,
        verdict: verdict.as_str().to_owned(),
        blockers,
        providers: ProvidersAudit {
            status: providers_status,
            audited_count: AUDITED_PROVIDERS.len(),
            independent_count,
            items: provider_audits,
        },
        schedules: schedules_outcome.audit,
        daemon: daemon_outcome.audit,
    }
}

/// Handle `GET`/`HEAD /v1/standalone/cutover`.
pub(crate) fn respond(
    head: &Head,
    snap: &Snapshot,
    paths: &StandaloneCutoverPaths,
    now: DateTime<Utc>,
) -> Response {
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unexpected_query");
    }
    let report = collect_cutover_readiness(snap, paths, now);
    json_response(
        200,
        &serde_json::to_value(&report).expect("serializable standalone cutover response"),
    )
}
