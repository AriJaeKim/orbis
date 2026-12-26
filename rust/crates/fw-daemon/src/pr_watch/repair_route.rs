//! The 429 answer of `POST /v1/prs/{id}/ci-rerun` once every requested run has used its rerun.
//! It carries a drafted repair packet, or the gate that refused one.
#![forbid(unsafe_code)]

use super::{PrWatchError, PrWatcher};
use crate::{slot_refill_publisher::live::pacing_gate_with_toggles, toggles::ToggleStore};
use chrono::{DateTime, Utc};
use fw_core::slot_refill::ProviderGateDecision;
use fw_http_proto::{Response, SCHEMA_VERSION, json_response, sanitize};
use serde_json::{Value, json};

/// Providers that can take a repair packet.
const REPAIR_PROVIDERS: [&str; 3] = ["codex", "claude", "gemini"];

/// The least restrictive pacing across providers that can take the repair. Unreadable
/// settings hold.
fn repair_pacing(status: &Value, toggles: Option<&ToggleStore>) -> ProviderGateDecision {
    let state = match toggles.map(ToggleStore::load).transpose() {
        Ok(state) => state,
        Err(_) => return ProviderGateDecision::Hold,
    };
    let mut modes = json!({"provider_pacing_modes": status["provider_pacing_modes"]});
    crate::runtime::overlay_persisted_pacing_modes(&mut modes, &Value::Null, state.as_ref());
    let gates = REPAIR_PROVIDERS
        .map(|provider| pacing_gate_with_toggles(status, &modes, state.as_ref(), provider));
    [ProviderGateDecision::Allow, ProviderGateDecision::StepDown]
        .into_iter()
        .find(|gate| gates.contains(gate))
        .unwrap_or(ProviderGateDecision::Hold)
}

pub(crate) fn rerun_exhausted(
    watcher: &PrWatcher,
    id: &str,
    run_id: Option<u64>,
    status: &Value,
    toggles: Option<&ToggleStore>,
    open_pr_count: Option<usize>,
    now: DateTime<Utc>,
) -> Response {
    let pacing = repair_pacing(status, toggles);
    let repair = watcher
        .draft_exhausted_repair(id, run_id, pacing, open_pr_count, now)
        .unwrap_or_else(
            |PrWatchError { code, .. }| json!({"status": "unavailable", "error": code}),
        );
    json_response(
        429,
        &sanitize(&json!({
            "schema_version": SCHEMA_VERSION,
            "error": {"code": "ci_rerun_budget_exhausted"},
            "repair": repair,
        })),
    )
}
