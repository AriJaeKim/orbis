//! `fw-hooks`: native Fleet Watch hook and statusline implementations.

pub mod auto_refill;
pub mod post_build_hygiene;
pub mod child_checkpoint;
pub mod cli;
pub mod core_compat;
pub mod dispatch_gate_hook;
pub mod doctor;
pub mod doctor_repair;
mod event;
pub mod guards;
pub mod handoff_snapshot;
pub mod inject;
pub mod lesson_prompt_inject;
pub mod output_spill;
pub mod polymath_research;
mod prompt_brief;
pub mod prompt_cache_guard;
pub mod rag_inject;
pub mod registry;
pub mod saved_view;
pub mod surgical_read_guard;
pub mod write_security_scan;
pub mod team_gate;
mod token_guard;
mod turn_budget;
pub mod usage_hook;
pub mod usage_statusline;

/// Optional deterministic clock used by the cross-language contract harness.
pub fn contract_now() -> Option<f64> {
    let value = std::env::var("FLEET_WATCH_TEST_NOW").ok()?;
    chrono::DateTime::parse_from_rfc3339(&value)
        .ok()
        .map(|date| date.timestamp() as f64 + f64::from(date.timestamp_subsec_nanos()) / 1e9)
}
