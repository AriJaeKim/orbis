use super::*;
use crate::dispatch_eval::ASTRA_MODEL;

fn healthy_snapshot() -> (Value, Value) {
    let as_of = "2026-04-20T12:00:00Z";
    let reset = "2026-04-20T18:00:00Z";
    let status = json!({
        "ok": true,
        "stale": false,
        "snapshot_at": as_of,
        "ram_used_pct": 40.0,
        "provider_pacing_modes": {},
        "meters": {
            "codex": {
                "ok": true,
                "as_of": as_of,
                "five_hour": { "pct": 10.0, "resets_at": reset },
                "weekly": { "pct": 20.0, "window_min": 10080, "resets_at": reset }
            },
            "claude": {
                "ok": true,
                "as_of": as_of,
                "five_hour": { "pct": 10.0, "resets_at": reset },
                "weekly": { "pct": 20.0, "window_min": 10080, "resets_at": reset }
            },
            "antigravity": {
                "ok": true,
                "as_of": as_of,
                "five_hour": { "pct": 10.0, "resets_at": reset },
                "weekly": { "pct": 20.0, "window_min": 10080, "resets_at": reset }
            }
        }
    });
    let providers = json!({
        "codex": { "enabled": true, "available": true, "installed": true, "authenticated": true },
        "openai": { "enabled": true, "available": true, "installed": true, "authenticated": true },
        "claude": { "enabled": true, "available": true, "installed": true, "authenticated": true },
        "agy": { "enabled": true, "available": true, "installed": true, "authenticated": true },
        "antigravity": { "enabled": true, "available": true, "installed": true, "authenticated": true }
    });
    (status, providers)
}

fn fixed_time() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-04-20T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

#[test]
fn retired_or_sundowned_configured_model_pin_is_rejected_before_dispatch() {
    let (status, mut providers) = healthy_snapshot();
    providers["claude"]["models"] = json!([
        { "id": "claude-opus-5-5", "sundowned": true, "enabled": true },
        { "id": "claude-opus-5-6", "enabled": true },
        { "id": "claude-sonnet-5-5", "retired": true, "enabled": true }
    ]);
    let snap = Snapshot { status: &status.into(), providers: &providers };
    let policy = AutoRoutePolicy::default();
    for retired in ["claude-opus-5-5", "claude-sonnet-5-5"] {
        let err = admit_pin(
            &snap,
            "claude",
            Some(retired),
            None,
            &policy,
            None,
            false,
            ComputeContext::default(),
            false,
            None,
            fixed_time(),
        )
        .unwrap_err();
        assert_eq!(err, "scheduled_model_retired", "{retired}");
    }
    let ok = admit_pin(
        &snap,
        "claude",
        Some("claude-opus-5-6"),
        None,
        &policy,
        None,
        false,
        ComputeContext::default(),
        false,
        None,
        fixed_time(),
    )
    .unwrap();
    assert_eq!(ok.as_deref(), Some("claude-opus-5-6"));
}

#[test]
fn non_cloud_pin_validates_retired_flag_and_effort_options() {
    let (status, mut providers) = healthy_snapshot();
    providers["qwen4"] = json!({
        "enabled": true,
        "available": true,
        "models": [
            { "id": "qwen-old", "retired": true, "enabled": true },
            { "id": "qwen-new", "enabled": true, "supported_effort_levels": ["low"] }
        ]
    });
    let snap = Snapshot { status: &status.into(), providers: &providers };
    let policy = AutoRoutePolicy::default();
    let mem = crate::host::snapshot_from_bytes(100, 40);
    assert_eq!(
        admit_pin(
            &snap, "qwen4", Some("qwen-old"), None, &policy, None, false,
            ComputeContext::default(), false, mem, fixed_time(),
        )
        .unwrap_err(),
        "scheduled_model_retired"
    );
    assert_eq!(
        admit_pin(
            &snap, "qwen4", Some("qwen-new"), Some("high"), &policy, None, false,
            ComputeContext::default(), false, mem, fixed_time(),
        )
        .unwrap_err(),
        "scheduled_model_unavailable"
    );
    assert_eq!(
        admit_pin(
            &snap, "qwen4", Some("qwen-new"), Some("low"), &policy, None, false,
            ComputeContext::default(), false, mem, fixed_time(),
        )
        .unwrap()
        .as_deref(),
        Some("qwen-new")
    );
}

#[test]
fn auto_cli_rejects_route_whose_effort_is_not_offered_by_resulting_model() {
    use crate::dispatch_eval::effort_matrix::with_low_only_offer;
    let (status, mut providers) = healthy_snapshot();
    providers["claude"]["enabled"] = json!(false);
    providers["antigravity"]["enabled"] = json!(false);
    providers["codex"]["models"] = json!([
        { "id": ASTRA_MODEL, "supported_effort_levels": ["high"] }
    ]);
    // Discovery says Astra only supports "low", while configured matrix asks for "high".
    with_low_only_offer(ProviderKind::Codex, ASTRA_MODEL, || {
        assert!(
            auto_cli(
                &status.clone().into(),
                &providers,
                None,
                false,
                None,
                false,
                fixed_time(),
                &AutoRoutePolicy::default(),
            )
            .is_none()
        );
    });
}

#[test]
fn claude_aliases_resolve_to_canonical_model_before_retired_check() {
    let (status, mut providers) = healthy_snapshot();
    providers["claude"]["models"] = json!([
        { "id": "claude-opus-5-6", "sundowned": true, "enabled": true },
        { "id": "claude-sonnet-5-6", "retired": true, "enabled": true },
        { "id": "claude-haiku-5-5", "retired": true, "enabled": true }
    ]);
    let snap = Snapshot { status: &status.clone().into(), providers: &providers };
    let policy = AutoRoutePolicy::default();
    for alias in ["opus", "OPUS", "sonnet", "haiku"] {
        let err = admit_pin(
            &snap,
            "claude",
            Some(alias),
            None,
            &policy,
            None,
            false,
            ComputeContext::default(),
            false,
            None,
            fixed_time(),
        )
        .unwrap_err();
        assert_eq!(err, "scheduled_model_retired", "alias {alias}");
    }

    providers["claude"]["models"] = json!([
        { "id": "claude-opus-5-6", "enabled": true },
        { "id": "claude-sonnet-5-6", "enabled": true },
        { "id": "claude-haiku-5-5", "enabled": true }
    ]);
    let snap = Snapshot { status: &status.into(), providers: &providers };
    for alias in ["opus", "sonnet", "haiku"] {
        assert_eq!(
            admit_pin(
                &snap,
                "claude",
                Some(alias),
                None,
                &policy,
                None,
                false,
                ComputeContext::default(),
                false,
                None,
                fixed_time(),
            )
            .unwrap()
            .as_deref(),
            Some(alias),
            "alias {alias}"
        );
    }
}
