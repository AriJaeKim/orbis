use std::collections::BTreeSet;

use super::*;

#[test]
fn provider_auth_rejects_t3_userdata_even_if_flag_says_false() {
    let mut snap = ready_snapshot();
    snap.providers[2].auth_source_path =
        Some(r"C:\Users\example-user\.t3\userdata\providers\antigravity\auth.json".to_string());
    snap.providers[2].uses_t3_userdata = Some(false);

    let report = evaluate_standalone_cutover_default(&snap);
    assert_eq!(report.verdict, CutoverVerdict::Blocked);
    assert!(!report.can_disable_t3);

    let auth = report.check(CheckId::ProviderAuth).unwrap();
    assert_eq!(auth.status, CheckStatus::Fail);
    assert_eq!(auth.metrics["provider.agy.t3_independent"], "false");
    assert_eq!(auth.metrics["provider.agy.status"], "fail");
    assert!(auth.blockers.iter().any(|b| {
        b.code == "provider_auth_depends_on_t3_userdata" && b.subject.as_deref() == Some("agy")
    }));
}

#[test]
fn provider_auth_rejects_t3_userdata_in_inspected_paths_and_missing_required() {
    let mut snap = ready_snapshot();
    snap.providers[0]
        .inspected_paths
        .push("C:/Users/example-user/.t3/userdata/providers/claude/cache.db".to_string());
    snap.providers.retain(|p| p.provider_id != "bonsai");

    let report = evaluate_standalone_cutover_default(&snap);
    assert_eq!(report.verdict, CutoverVerdict::Blocked);
    assert!(!report.can_disable_t3);

    let auth = report.check(CheckId::ProviderAuth).unwrap();
    assert_eq!(auth.metrics["verified_providers"], UNKNOWN_VALUE);
    assert_eq!(auth.metrics["unknown_providers"], "1");
    assert_eq!(auth.metrics["provider.bonsai.status"], UNKNOWN_VALUE);
    assert!(auth.blockers.iter().any(|b| {
        b.code == "provider_inspected_path_depends_on_t3_userdata"
            && b.subject.as_deref() == Some("claude")
    }));
    assert!(auth.blockers.iter().any(|b| {
        b.code == "provider_probe_missing"
            && b.kind == BlockerKind::UnknownProbe
            && b.subject.as_deref() == Some("bonsai")
    }));
}

#[test]
fn provider_auth_rejects_duplicate_case_insensitive_probes() {
    let mut snap = ready_snapshot();
    snap.providers.push(ProviderAuthProbe {
        provider_id: "CLAUDE".to_string(),
        native_auth_ok: Some(true),
        auth_source_path: Some("C:/Users/example-user/.claude/alt.json".to_string()),
        uses_t3_userdata: Some(false),
        inspected_paths: Vec::new(),
    });

    let report = evaluate_standalone_cutover_default(&snap);
    assert_eq!(report.verdict, CutoverVerdict::Blocked);
    assert!(
        report
            .blockers_for(CheckId::ProviderAuth)
            .iter()
            .any(|b| b.code == "duplicate_provider_probe"
                && b.subject.as_deref() == Some("claude"))
    );
}

#[test]
fn tailscale_distinguishes_unread_peer_probe_from_zero_observed_peers() {
    let mut unread = ready_snapshot();
    unread.tailscale.peers = None;
    let unread_report = evaluate_standalone_cutover_default(&unread);
    assert_eq!(unread_report.verdict, CutoverVerdict::Unknown);
    assert!(!unread_report.can_disable_t3);
    let ts_unread = unread_report.check(CheckId::TailscaleDispatch).unwrap();
    assert_eq!(ts_unread.metrics["total_peers"], UNKNOWN_VALUE);
    assert_eq!(ts_unread.metrics["reachable_peers"], UNKNOWN_VALUE);

    let mut empty = ready_snapshot();
    empty.tailscale.peers = Some(Vec::new());
    let empty_report = evaluate_standalone_cutover_default(&empty);
    assert_eq!(empty_report.verdict, CutoverVerdict::Blocked);
    assert!(!empty_report.can_disable_t3);
    let ts_empty = empty_report.check(CheckId::TailscaleDispatch).unwrap();
    assert_eq!(ts_empty.metrics["total_peers"], "0");
    assert_eq!(ts_empty.metrics["reachable_peers"], "0");
    assert!(
        ts_empty
            .blockers
            .iter()
            .any(|b| b.code == "insufficient_reachable_tailscale_peers")
    );
}

#[test]
fn tailscale_unprobed_peer_reports_unknown_reachable_count_never_zero() {
    let mut snap = ready_snapshot();
    snap.tailscale.peers = Some(vec![TailscalePeerProbe {
        peer_id: "mac-mini".to_string(),
        required: false,
        tailscale_reachable: None,
        dispatch_reachable: None,
        latency_ms: None,
    }]);

    let report = evaluate_standalone_cutover_default(&snap);
    assert_eq!(report.verdict, CutoverVerdict::Unknown);
    assert!(!report.can_disable_t3);
    let ts = report.check(CheckId::TailscaleDispatch).unwrap();
    assert_eq!(ts.metrics["total_peers"], "1");
    assert_eq!(ts.metrics["reachable_peers"], UNKNOWN_VALUE);
    assert_eq!(ts.metrics["peer.mac-mini.latency_ms"], UNKNOWN_VALUE);
    assert!(
        ts.blockers
            .iter()
            .any(|b| b.code == "tailscale_reachable_peers_unknown")
    );
}

#[test]
fn ui_connectivity_blocks_t3_binding_stale_heartbeat_and_zero_sessions() {
    let mut snap = ready_snapshot();
    snap.ui.desktop = Some(UiClientProbe {
        connected_to_daemon: Some(true),
        still_bound_to_t3: Some(true),
        active_sessions: Some(0),
        last_heartbeat_age_secs: Some(121),
    });
    snap.ui.phone = None;

    let report = evaluate_standalone_cutover_default(&snap);
    assert_eq!(report.verdict, CutoverVerdict::Blocked);
    assert!(!report.can_disable_t3);

    let ui = report.check(CheckId::UiConnectivity).unwrap();
    assert_eq!(ui.status, CheckStatus::Fail);
    assert_eq!(ui.metrics["desktop.status"], "fail");
    assert_eq!(ui.metrics["phone.status"], UNKNOWN_VALUE);
    assert_eq!(ui.metrics["phone.active_sessions"], UNKNOWN_VALUE);

    let codes: BTreeSet<&str> = ui.blockers.iter().map(|b| b.code).collect();
    assert!(codes.contains("ui_still_bound_to_t3"));
    assert!(codes.contains("ui_zero_active_sessions"));
    assert!(codes.contains("ui_heartbeat_stale"));
    assert!(codes.contains("ui_probe_unknown"));
}

#[test]
fn invalid_policy_fails_closed() {
    let policy = CutoverPolicy {
        required_providers: Vec::new(),
        min_reachable_peers: 0,
        require_desktop_ui: false,
        require_phone_ui: false,
        max_ui_heartbeat_age_secs: Some(60),
    };

    let report = evaluate_standalone_cutover(&ready_snapshot(), &policy);
    assert_eq!(report.verdict, CutoverVerdict::Blocked);
    assert!(!report.can_disable_t3);
    let codes: BTreeSet<&str> = report.blockers.iter().map(|b| b.code).collect();
    assert!(codes.contains("empty_required_providers"));
    assert!(codes.contains("invalid_min_reachable_peers"));
    assert!(codes.contains("no_required_ui_surface"));
}

#[test]
fn checklist_and_json_render_deterministically_with_escaped_strings() {
    let mut snap = ready_snapshot();
    snap.providers[0].auth_source_path =
        Some(r#"C:\Users\example-user\.t3\userdata\"quoted"\claude.json"#.to_string());

    let report = evaluate_standalone_cutover_default(&snap);
    let checklist = report.render_checklist();
    assert!(checklist.contains("verdict=blocked"));
    assert!(checklist.contains("can_disable_t3=false"));
    assert!(checklist.contains("provider_auth_depends_on_t3_userdata"));

    let json = report.to_json();
    assert!(json.starts_with("{\"schema_version\":1,\"verdict\":\"blocked\""));
    assert!(json.contains("\"can_disable_t3\":false"));
    assert!(json.contains(r#"\\\"quoted\"\\claude.json"#));
    assert!(json.ends_with("]}"));
}

#[test]
fn provider_t3_independence_handles_clean_path_flag_and_unknown_cases() {
    let mut snap = ready_snapshot();
    // Clean path alone proves independence when uses_t3_userdata is None.
    snap.providers[0].uses_t3_userdata = None;
    // Explicit false flag alone proves independence when auth_source_path is None (e.g., env/keychain).
    snap.providers[1].auth_source_path = None;
    snap.providers[1].uses_t3_userdata = Some(false);
    assert!(evaluate_standalone_cutover_default(&snap).is_ready());

    // Neither path nor flag provided -> fail closed as Unknown.
    snap.providers[3].auth_source_path = None;
    snap.providers[3].uses_t3_userdata = None;
    let report = evaluate_standalone_cutover_default(&snap);
    assert_eq!(report.verdict, CutoverVerdict::Unknown);
    assert!(!report.can_disable_t3);
    let auth = report.check(CheckId::ProviderAuth).unwrap();
    assert_eq!(
        auth.metrics["provider.bonsai.t3_independent"],
        UNKNOWN_VALUE
    );
    assert!(auth.blockers.iter().any(|b| {
        b.code == "provider_t3_independence_unknown" && b.subject.as_deref() == Some("bonsai")
    }));
}

#[test]
fn optional_ui_surface_allows_missing_probe_but_still_blocks_t3_binding() {
    let policy = CutoverPolicy {
        require_phone_ui: false,
        ..CutoverPolicy::default()
    };

    let mut snap = ready_snapshot();
    snap.ui.phone = None;
    let ready = evaluate_standalone_cutover(&snap, &policy);
    assert!(ready.is_ready());
    let ui = ready.check(CheckId::UiConnectivity).unwrap();
    assert_eq!(ui.metrics["phone.status"], "not_required");
    assert_eq!(ui.metrics["phone.active_sessions"], UNKNOWN_VALUE);

    snap.ui.phone = Some(UiClientProbe {
        connected_to_daemon: Some(false),
        still_bound_to_t3: Some(true),
        active_sessions: Some(1),
        last_heartbeat_age_secs: Some(5),
    });
    let blocked = evaluate_standalone_cutover(&snap, &policy);
    assert_eq!(blocked.verdict, CutoverVerdict::Blocked);
    assert!(!blocked.can_disable_t3);
    assert!(
        blocked
            .blockers_for(CheckId::UiConnectivity)
            .iter()
            .any(|b| b.code == "ui_still_bound_to_t3" && b.subject.as_deref() == Some("phone"))
    );
}

#[test]
fn optional_unprobed_tailscale_peer_passes_when_required_peer_satisfies_threshold() {
    let mut snap = ready_snapshot();
    snap.tailscale
        .peers
        .as_mut()
        .unwrap()
        .push(TailscalePeerProbe {
            peer_id: "optional-mac".to_string(),
            required: false,
            tailscale_reachable: None,
            dispatch_reachable: None,
            latency_ms: None,
        });

    let report = evaluate_standalone_cutover_default(&snap);
    assert!(report.is_ready());
    let ts = report.check(CheckId::TailscaleDispatch).unwrap();
    assert_eq!(ts.metrics["total_peers"], "2");
    assert_eq!(ts.metrics["reachable_peers"], UNKNOWN_VALUE);
    assert!(ts.summary.contains("at least 1 peer(s)"));
}
