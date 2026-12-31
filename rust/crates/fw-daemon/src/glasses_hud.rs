//! XREAL smart-glasses HUD telemetry snapshot built from live daemon inputs. Honesty
//! contract: an unobserved reading serializes as `null` (numbers) or `"unknown"` (states),
//! never `0` or a guess. Field names match the desktop `XrealHudTelemetry` (camelCase).
#![forbid(unsafe_code)]

use fw_http_proto::{Response, SCHEMA_VERSION, error, json_response};
use serde::Serialize;
use serde_json::Value;

/// Resident-memory budget for the daemon when it drives the smart-glasses HUD.
pub const SMART_GLASSES_RSS_BUDGET_BYTES: u64 = 15 * 1024 * 1024;
/// Serialized state for any sensor or display reading the daemon cannot observe.
pub const UNKNOWN: &str = "unknown";
/// `rssBudgetStatus` values when RSS was observed (at the budget is within it).
pub const RSS_WITHIN_BUDGET: &str = "within_budget";
pub const RSS_OVER_BUDGET: &str = "over_budget";
/// `glassesConnection` values when a glasses display link reports its state.
pub const GLASSES_CONNECTED: &str = "connected";
pub const GLASSES_DISCONNECTED: &str = "disconnected";
/// Providers shown on the HUD strip, in display order.
pub const HUD_PROVIDERS: [&str; 3] = ["Claude", "Codex", "Gemini"];
/// A resource-history RSS sample older than this is stale and reads as unknown.
pub const MAX_RSS_SAMPLE_AGE_MS: u64 = 15_000;
const PERCENT_MAX: f64 = 100.0;
const BYTES_PER_GB: f64 = 1_000_000_000.0;

/// Provider pacing reading supplied by the daemon's usage meters.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProviderPacing {
    pub provider: String,
    pub used_pct: Option<f64>,
    pub status: Option<String>,
}

/// CORE gate queue state supplied by the live gate-queue route.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GateQueue {
    pub queued: u32,
    pub running: u32,
    pub next_approval: Option<String>,
}

/// Live inputs. `None` means the daemon could not observe that reading.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HudInputs {
    pub sampled_at_ms: Option<u64>,
    pub daemon_rss_bytes: Option<u64>,
    pub active_agents: Option<u32>,
    pub gate_queue: Option<GateQueue>,
    pub providers: Vec<ProviderPacing>,
    pub host_ram_used_pct: Option<f64>,
    pub disk_free_bytes: Option<u64>,
    pub daemon_latency_ms: Option<u64>,
    /// No glasses sensor exists yet, so callers pass `None` until one does.
    pub glasses_connected: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HudProvider {
    pub provider: &'static str,
    pub used_pct: Option<f64>,
    pub verified: bool,
    pub status_label: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct HudGateQueue {
    pub queued: u32,
    pub running: u32,
}

/// Snapshot served to the glasses HUD.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HudSnapshot {
    #[serde(rename = "schema_version")]
    pub schema_version: u8,
    pub sampled_at_ms: Option<u64>,
    pub active_streams: Option<u32>,
    pub providers: Vec<HudProvider>,
    pub ram_headroom_pct: Option<f64>,
    pub ram_verified: bool,
    pub disk_headroom_gb: Option<f64>,
    pub disk_verified: bool,
    pub next_approval_alert: Option<String>,
    pub approvals_verified: bool,
    pub gate_queue: Option<HudGateQueue>,
    pub daemon_rss_bytes: Option<u64>,
    pub rss_budget_bytes: u64,
    pub rss_budget_status: &'static str,
    pub daemon_latency_ms: Option<u64>,
    pub glasses_connection: &'static str,
}

/// A percentage is a reading only when finite and within `0..=100`.
fn valid_pct(value: Option<f64>) -> Option<f64> {
    value.filter(|pct| pct.is_finite() && (0.0..=PERCENT_MAX).contains(pct))
}

fn non_blank(text: Option<&str>) -> Option<String> {
    text.map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// Compares an observed RSS with the smart-glasses budget.
pub fn rss_budget_status(rss_bytes: Option<u64>) -> &'static str {
    match rss_bytes {
        None => UNKNOWN,
        Some(bytes) if bytes <= SMART_GLASSES_RSS_BUDGET_BYTES => RSS_WITHIN_BUDGET,
        Some(_) => RSS_OVER_BUDGET,
    }
}

fn hud_provider(name: &'static str, inputs: &[ProviderPacing]) -> HudProvider {
    let matches = |p: &&ProviderPacing| p.provider.eq_ignore_ascii_case(name);
    let reading = inputs.iter().find(matches);
    let used_pct = valid_pct(reading.and_then(|item| item.used_pct));
    let status_label = non_blank(reading.and_then(|item| item.status.as_deref()))
        .unwrap_or_else(|| UNKNOWN.to_owned());
    HudProvider {
        provider: name,
        used_pct,
        verified: used_pct.is_some(),
        status_label,
    }
}

/// Builds the HUD snapshot. Missing or invalid readings stay `null`/`"unknown"`.
pub fn build_hud_snapshot(inputs: &HudInputs) -> HudSnapshot {
    let daemon_rss_bytes = inputs.daemon_rss_bytes.filter(|bytes| *bytes > 0);
    let ram_headroom_pct = valid_pct(inputs.host_ram_used_pct).map(|used| PERCENT_MAX - used);
    let disk_headroom_gb = inputs.disk_free_bytes.map(|b| b as f64 / BYTES_PER_GB);
    let gate = inputs.gate_queue.as_ref();
    HudSnapshot {
        schema_version: SCHEMA_VERSION,
        sampled_at_ms: inputs.sampled_at_ms,
        active_streams: inputs.active_agents,
        providers: HUD_PROVIDERS
            .map(|n| hud_provider(n, &inputs.providers))
            .into(),
        ram_headroom_pct,
        ram_verified: ram_headroom_pct.is_some(),
        disk_headroom_gb,
        disk_verified: disk_headroom_gb.is_some(),
        next_approval_alert: gate.and_then(|queue| non_blank(queue.next_approval.as_deref())),
        approvals_verified: gate.is_some(),
        gate_queue: gate.map(|queue| HudGateQueue {
            queued: queue.queued,
            running: queue.running,
        }),
        daemon_rss_bytes,
        rss_budget_bytes: SMART_GLASSES_RSS_BUDGET_BYTES,
        rss_budget_status: rss_budget_status(daemon_rss_bytes),
        daemon_latency_ms: inputs.daemon_latency_ms,
        glasses_connection: match inputs.glasses_connected {
            Some(true) => GLASSES_CONNECTED,
            Some(false) => GLASSES_DISCONNECTED,
            None => UNKNOWN,
        },
    }
}

/// Latest daemon RSS from the resource-telemetry history (`{"samples":[...]}`).
/// A missing, stale, future, foreign-process or zero sample reads as `None`.
pub fn latest_rss_from_history(history: &Value, now_ms: u64) -> Option<u64> {
    let last = history.get("samples")?.as_array()?.last()?;
    let age_ms = now_ms.checked_sub(last.get("sampled_at_ms")?.as_u64()?)?;
    let own_pid = last.get("pid")?.as_u64()? == u64::from(std::process::id());
    let bytes = last.get("resident_bytes")?.as_u64()?;
    (own_pid && age_ms <= MAX_RSS_SAMPLE_AGE_MS && bytes > 0).then_some(bytes)
}

/// Serves `GET /v1/glasses/hud`: the snapshot as JSON, or 400 on any query.
pub fn respond_glasses_hud(query: Option<&str>, inputs: &HudInputs) -> Response {
    if query.is_some_and(|query| !query.is_empty()) {
        return error(400, "unexpected_query");
    }
    let value = serde_json::to_value(build_hud_snapshot(inputs)).expect("serializable HUD");
    json_response(200, &value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const MIB: u64 = 1024 * 1024;
    const NOW_MS: u64 = 1_800_000_000_000;

    fn pacing(provider: &str, used_pct: Option<f64>, status: Option<&str>) -> ProviderPacing {
        ProviderPacing {
            provider: provider.into(),
            used_pct,
            status: status.map(str::to_owned),
        }
    }

    fn live_inputs() -> HudInputs {
        let next_approval = Some("  PR #42 merge  ".into());
        HudInputs {
            sampled_at_ms: Some(NOW_MS),
            daemon_rss_bytes: Some(12 * MIB),
            active_agents: Some(3),
            gate_queue: Some(GateQueue {
                queued: 2,
                running: 1,
                next_approval,
            }),
            providers: vec![
                pacing("claude", Some(48.5), Some("on pace")),
                pacing("Codex", Some(91.0), None),
            ],
            host_ram_used_pct: Some(62.5),
            disk_free_bytes: Some(250_000_000_000),
            daemon_latency_ms: Some(7),
            glasses_connected: None,
        }
    }

    #[test]
    fn real_values_flow_through() {
        let snap = build_hud_snapshot(&live_inputs());
        assert_eq!(snap.active_streams, Some(3));
        assert_eq!(snap.daemon_rss_bytes, Some(12 * MIB));
        assert_eq!(snap.rss_budget_status, RSS_WITHIN_BUDGET);
        assert_eq!(snap.ram_headroom_pct, Some(37.5));
        assert_eq!(snap.disk_headroom_gb, Some(250.0));
        assert!(snap.ram_verified && snap.disk_verified && snap.approvals_verified);
        assert_eq!(snap.next_approval_alert.as_deref(), Some("PR #42 merge"));
        assert_eq!(snap.gate_queue.map(|q| (q.queued, q.running)), Some((2, 1)));
        assert_eq!(snap.daemon_latency_ms, Some(7));
        let claude = &snap.providers[0];
        assert_eq!((claude.provider, claude.used_pct), ("Claude", Some(48.5)));
        assert!(claude.verified && claude.status_label == "on pace");
        assert!(snap.providers[1].verified && snap.providers[1].status_label == UNKNOWN);
    }

    #[test]
    fn missing_readings_stay_null_and_unknown() {
        let value = serde_json::to_value(build_hud_snapshot(&HudInputs::default())).unwrap();
        let keys = "sampledAtMs activeStreams ramHeadroomPct diskHeadroomGb nextApprovalAlert";
        let more = "gateQueue daemonRssBytes daemonLatencyMs";
        for key in keys.split(' ').chain(more.split(' ')) {
            assert!(value[key].is_null(), "{key} must be null, never fabricated");
        }
        assert_eq!(value["rssBudgetStatus"], UNKNOWN);
        assert_eq!(value["glassesConnection"], UNKNOWN);
        for flag in ["ramVerified", "diskVerified", "approvalsVerified"] {
            assert_eq!(value[flag], false);
        }
        let providers = value["providers"].as_array().unwrap();
        assert_eq!(providers.len(), HUD_PROVIDERS.len());
        for item in providers {
            assert!(item["usedPct"].is_null() && item["verified"] == false);
            assert_eq!(item["statusLabel"], UNKNOWN);
        }
        let text = serde_json::to_string(&value).unwrap();
        let zero_free = !text.contains(":0,") && !text.contains(":0}");
        assert!(
            zero_free,
            "unknown readings must not serialize as 0: {text}"
        );
    }

    #[test]
    fn invalid_readings_are_not_reported() {
        let mut inputs = HudInputs {
            daemon_rss_bytes: Some(0),
            host_ram_used_pct: Some(f64::NAN),
            providers: vec![
                pacing("Claude", Some(120.0), Some("   ")),
                pacing("Codex", Some(-1.0), None),
                pacing("Gemini", Some(f64::INFINITY), None),
                pacing("Unlisted", Some(10.0), None),
            ],
            ..HudInputs::default()
        };
        let snap = build_hud_snapshot(&inputs);
        assert_eq!(snap.daemon_rss_bytes, None);
        assert_eq!(snap.rss_budget_status, UNKNOWN);
        assert_eq!((snap.ram_headroom_pct, snap.ram_verified), (None, false));
        for provider in &snap.providers {
            assert!(provider.used_pct.is_none() && !provider.verified);
        }
        assert_eq!(snap.providers[0].status_label, UNKNOWN);
        inputs.host_ram_used_pct = Some(101.0);
        assert_eq!(build_hud_snapshot(&inputs).ram_headroom_pct, None);
    }

    #[test]
    fn rss_budget_threshold_is_inclusive() {
        let budget = SMART_GLASSES_RSS_BUDGET_BYTES;
        assert_eq!(budget, 15 * MIB);
        assert_eq!(rss_budget_status(Some(1)), RSS_WITHIN_BUDGET);
        assert_eq!(rss_budget_status(Some(budget)), RSS_WITHIN_BUDGET);
        assert_eq!(rss_budget_status(Some(budget + 1)), RSS_OVER_BUDGET);
        assert_eq!(rss_budget_status(None), UNKNOWN);
        let mut inputs = live_inputs();
        inputs.daemon_rss_bytes = Some(40 * MIB);
        let snap = build_hud_snapshot(&inputs);
        assert_eq!(snap.rss_budget_status, RSS_OVER_BUDGET);
    }

    #[test]
    fn empty_gate_queue_is_verified_with_no_alert() {
        let mut inputs = live_inputs();
        inputs.gate_queue = Some(GateQueue::default());
        inputs.glasses_connected = Some(false);
        let snap = build_hud_snapshot(&inputs);
        assert!(snap.approvals_verified && snap.next_approval_alert.is_none());
        assert_eq!(snap.gate_queue.map(|q| (q.queued, q.running)), Some((0, 0)));
        assert_eq!(snap.glasses_connection, GLASSES_DISCONNECTED);
    }

    #[test]
    fn rss_history_requires_fresh_own_nonzero_sample() {
        let pid = std::process::id();
        let rss = |at: u64, pid: u32, bytes: u64| {
            let row = json!({"sampled_at_ms": at, "pid": pid, "resident_bytes": bytes});
            latest_rss_from_history(&json!({ "samples": [row] }), NOW_MS)
        };
        assert_eq!(rss(NOW_MS - 5_000, pid, 9 * MIB), Some(9 * MIB));
        assert_eq!(rss(NOW_MS - MAX_RSS_SAMPLE_AGE_MS - 1, pid, MIB), None);
        assert_eq!(rss(NOW_MS + 1, pid, MIB), None);
        assert_eq!(rss(NOW_MS, pid.wrapping_add(1), MIB), None);
        assert_eq!(rss(NOW_MS, pid, 0), None);
        let empty = json!({"samples": []});
        assert_eq!(latest_rss_from_history(&empty, NOW_MS), None);
        assert_eq!(latest_rss_from_history(&json!({}), NOW_MS), None);
    }

    #[test]
    fn handler_serves_json_and_rejects_queries() {
        let response = respond_glasses_hud(None, &live_inputs());
        assert_eq!(response.status, 200);
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body["schema_version"], SCHEMA_VERSION);
        assert_eq!(body["activeStreams"], 3);
        assert_eq!(body["daemonRssBytes"], 12 * MIB);
        assert_eq!(body["rssBudgetBytes"], SMART_GLASSES_RSS_BUDGET_BYTES);
        assert_eq!(body["rssBudgetStatus"], RSS_WITHIN_BUDGET);
        assert_eq!(body["providers"][2]["provider"], "Gemini");
        assert_eq!(body["providers"][2]["usedPct"], Value::Null);
        assert_eq!(body["gateQueue"], json!({"queued": 2, "running": 1}));
        assert_eq!(respond_glasses_hud(Some(""), &live_inputs()).status, 200);
        assert_eq!(respond_glasses_hud(Some("x=1"), &live_inputs()).status, 400);
    }
}
