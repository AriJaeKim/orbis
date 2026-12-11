//! End-to-end integration tests for Fleet Watch's Harness-Agnostic Layer-3
//! modules (`harness_adapter`, `routing_receipt`, `turn_meter`).
#![forbid(unsafe_code)]

use fw_core::harness_adapter::{
    HarnessKind, MeterDeliveryChannel, NormalizedTurnEvent, default_capabilities,
    select_meter_channel, validate_turn_event,
};
use fw_core::routing_receipt::{
    REJECT_NO_LONGER_ELIGIBLE, RouteCandidate, RouteResolution, SelectorReply,
    prepare_eligible_menu, revalidate_and_decide,
};
use fw_core::turn_meter::{
    INJECTION_PLACEMENT, MAX_COMPACT_LINE_BYTES, MAX_MINIMAL_HUD_BYTES, TurnMeterInput,
    compute_snapshot, render_compact_line, render_minimal_hud,
};

fn make_candidate(id: &str, provider: &str, model: &str) -> RouteCandidate {
    RouteCandidate {
        id: id.to_string(),
        provider: provider.to_string(),
        model: model.to_string(),
        installed: true,
        enabled: true,
        login_valid: true,
        within_budget: true,
        within_quota: true,
    }
}

#[test]
fn freehand_end_to_end_layer3_pipeline_with_stale_fallback_and_meters() {
    // 1. Harness identification -> honest capabilities -> meter delivery channel.
    let harness = HarnessKind::parse("freehand").expect("parse freehand harness");
    assert_eq!(harness, HarnessKind::Freehand);

    let caps = default_capabilities(&harness);
    assert!(caps.supports_self_managed_context);
    assert!(caps.supports_turn_tail_meter);
    assert!(caps.prefix_kv_cache_sensitive);
    assert_eq!(
        caps.preferred_meter_channel,
        MeterDeliveryChannel::TurnTailFooter
    );

    let channel = select_meter_channel(
        &caps,
        &[
            MeterDeliveryChannel::McpTool,
            MeterDeliveryChannel::TurnTailFooter,
            MeterDeliveryChannel::StatusLine,
        ],
    );
    assert_eq!(channel, Some(MeterDeliveryChannel::TurnTailFooter));

    // 2. Host-filtered routing menu -> selector pick -> live re-validation fallback.
    let mut disabled = make_candidate("gemini-disabled", "gemini", "pro");
    disabled.enabled = false;
    let offered = prepare_eligible_menu(&[
        make_candidate("codex-5", "codex", "gpt-5"),
        make_candidate("claude-sonnet", "claude", "sonnet"),
        disabled,
    ]);
    assert_eq!(offered.len(), 2);
    assert_eq!(offered[0].id, "claude-sonnet");
    assert_eq!(offered[1].id, "codex-5");

    // Selector picks codex-5, but codex-5 loses quota before execution.
    let mut codex_stale = make_candidate("codex-5", "codex", "gpt-5");
    codex_stale.within_quota = false;
    let live = vec![
        make_candidate("claude-sonnet", "claude", "sonnet"),
        codex_stale,
    ];
    let selector_reply = SelectorReply::Selected {
        candidate_id: "codex-5".to_string(),
        selector_name: "local-router".to_string(),
        latency_ms: 9,
    };

    let receipt = revalidate_and_decide(
        None,
        &offered,
        &live,
        Some(&selector_reply),
        Some("claude-sonnet"),
        1_760_000_500,
    );
    assert!(!receipt.grants_tool_permission);
    assert!(receipt.invariants_hold());
    assert_eq!(receipt.resolution, RouteResolution::Fallback);
    assert_eq!(
        receipt.chosen_candidate_id.as_deref(),
        Some("claude-sonnet")
    );
    assert!(receipt.fallback_used);
    assert!(!receipt.host_accepted_selector);
    assert_eq!(
        receipt.rejection_reason.as_deref(),
        Some(REJECT_NO_LONGER_ELIGIBLE)
    );

    // 3. Normalized turn event validation -> TurnMeterInput -> compact & minimal HUD.
    let mut event = NormalizedTurnEvent::new(harness, "fh-session-42", 4, 1_760_000_505);
    event.input_tokens = Some(10_000);
    event.output_tokens = Some(2_400);
    event.cached_tokens = Some(8_800);
    event.cost_usd = Some(0.14);
    event.elapsed_secs = Some(252);
    assert_eq!(validate_turn_event(&event), Ok(()));

    let meter_input = TurnMeterInput {
        turn_index: event.turn_index,
        context_tokens_used: Some(84_000),
        context_tokens_limit: Some(200_000),
        session_input_tokens: event.input_tokens,
        session_output_tokens: event.output_tokens,
        session_cached_tokens: event.cached_tokens,
        session_cost_usd: event.cost_usd,
        elapsed_secs: event.elapsed_secs,
        quota_used_pct: Some(19.0),
        pace_state: Some("catch_up".to_string()),
        reset_in_secs: Some(2 * 86_400 + 4 * 3_600),
    };

    let snap = compute_snapshot(&meter_input);
    assert_eq!(snap.injection_placement, INJECTION_PLACEMENT);

    let compact = render_compact_line(&meter_input);
    assert!(compact.len() <= MAX_COMPACT_LINE_BYTES);
    assert!(compact.bytes().all(|b| (0x20..=0x7E).contains(&b)));
    assert_eq!(
        compact,
        "[FW t4] ctx 42% (84k/200k) | tok 12.4k (88% cache) | $0.14 | 4m12s | wk 19% catch_up | rst 2d04h"
    );

    let hud = render_minimal_hud(&meter_input);
    assert!(hud.len() <= MAX_MINIMAL_HUD_BYTES);
    assert!(hud.bytes().all(|b| (0x20..=0x7E).contains(&b)));
    assert_eq!(hud, "t4 ctx 42% | wk 19% catch_up | $0.14");
}

#[test]
fn fail_closed_unknown_metrics_never_coerce_to_zero_across_layer3() {
    // Unknown custom harness stays fail-closed on capabilities.
    let custom = HarnessKind::parse("custom-wearable-harness").expect("parse custom harness");
    let caps = default_capabilities(&custom);
    assert!(!caps.supports_hooks);
    assert!(!caps.supports_mcp);
    assert!(caps.prefix_kv_cache_sensitive);
    assert_eq!(
        select_meter_channel(&caps, &[MeterDeliveryChannel::CliStdout]),
        Some(MeterDeliveryChannel::CliStdout)
    );

    // Sparse turn event keeps all optional metrics None.
    let event = NormalizedTurnEvent::new(custom, "wearable-sess-1", 1, 1_760_000_600);
    assert_eq!(validate_turn_event(&event), Ok(()));
    assert_eq!(event.input_tokens, None);
    assert_eq!(event.cost_usd, None);

    // Feeding unknown/unmeasured metrics into TurnMeterInput renders explicit unknowns, never 0%/$0.00.
    let meter_input = TurnMeterInput {
        turn_index: event.turn_index,
        session_input_tokens: event.input_tokens,
        session_output_tokens: event.output_tokens,
        session_cached_tokens: event.cached_tokens,
        session_cost_usd: event.cost_usd,
        elapsed_secs: event.elapsed_secs,
        ..Default::default()
    };

    let compact = render_compact_line(&meter_input);
    assert!(compact.len() <= MAX_COMPACT_LINE_BYTES);
    assert!(compact.contains("ctx unknown"));
    assert!(compact.contains("wk unknown"));
    assert!(!compact.contains("0%"));
    assert!(!compact.contains("$0.00"));

    let hud = render_minimal_hud(&meter_input);
    assert!(hud.len() <= MAX_MINIMAL_HUD_BYTES);
    assert!(hud.contains("ctx unknown"));
    assert!(hud.contains("wk unknown"));
    assert!(!hud.contains("0%"));
    assert!(!hud.contains("$0.00"));
}
