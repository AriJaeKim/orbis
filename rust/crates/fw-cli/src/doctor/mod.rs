//! `fleet-watch doctor [--json] [--plan [--select LIST]] [--skill-dir DIR] [--config PATH]
//! [--bin-dir DIR]... [--max-snapshot-age SECONDS] [--now ISO]`
//!
//! Native, read-only setup diagnostics: the Rust port of the core checks in
//! `usage-ledger/scripts/setup_doctor.py` and the explicit-choice planner in
//! `usage-ledger/scripts/setup_plan.py`.
//!
//! Checks: config validity and schema (strict JSON, no duplicate keys, T3 integration shape,
//! versioned provider registry), configured-provider auth presence, daemon heartbeat and
//! snapshot freshness, `daemon/local-api.json` schema and live `/v1/health` reachability,
//! native binary availability (`fw-daemon`, `fw-hooks`/`fw-hook-shim`, `fw-mcp`) and a
//! writable state/lock directory.
//!
//! Privacy: output carries fixed reason codes, provider ids and environment variable *names*
//! only. Secret values, file contents and local paths are never emitted; every user-derived
//! string still passes through [`crate::redact::scrub`] as defense in depth.
//!
//! The only host write is the state-directory probe: a uniquely named empty file created with
//! `create_new` inside `<skill-dir>/daemon` and removed immediately. `--plan` never probes and
//! never writes anything.
//!
//! Exit codes match `fleet-watch status --check-ready`: `0` ready (warnings allowed),
//! `1` when any blocking check fails (or, with `--plan`, when no plan can be produced),
//! `2` for invalid arguments.

use serde_json::{Value, json};

use crate::ready;

mod checks;
mod config_check;
#[path = "../doctor_context_precedence.rs"]
mod context_precedence;
mod local_api;
#[path = "../doctor_onboarding.rs"]
mod onboarding;
mod plan;
mod soak;
mod sync_stream;
mod types;

#[cfg(test)]
mod tests;

pub use config_check::t3_enabled;
pub use plan::{parse_selection, run_plan};
pub use soak::run_soak_check;
pub use types::{
    Capabilities, CapabilityState, CapabilityVerdict, Check, CheckState, DoctorInputs,
    DoctorOutcome,
};

pub const DOCTOR_SCHEMA: &str = "fleet-watch.doctor/1";
pub const PLAN_SCHEMA: &str = "fleet-watch.setup-plan/1";
pub const SOAK_CHECK_SCHEMA: &str = "fleet-watch.soak-check/1";
pub const DOCTOR_SCHEMA_VERSION: u32 = 1;
/// Same 1 MiB bound as `setup_doctor.py` (`CONFIG_BYTES`).
pub const CONFIG_MAX_BYTES: usize = 1024 * 1024;

/// Optional components, in `setup_plan.py` order. `saved_reader` is always selected.
pub const OPTIONAL: [&str; 5] = [
    "watcher",
    "statusline",
    "advisory_hooks",
    "collaboration",
    "mcp",
];
pub const BASE_COMPONENT: &str = "saved_reader";

const SOAK_HTTP_CONNECT_TIMEOUT_SECS: u64 = 2;
const SOAK_HTTP_READ_TIMEOUT_SECS: u64 = 5;

fn gather(
    inputs: &DoctorInputs,
    probe_writable: bool,
) -> (Vec<Check>, types::Facts, Option<bool>) {
    let mut facts = types::Facts::default();
    let mut checks = Vec::new();
    let root = match config_check::skill_root(&inputs.skill_dir) {
        Ok(root) => {
            checks.push(Check::new("skill_dir", CheckState::Ok, "skill_dir_present"));
            Some(root)
        }
        Err(code) => {
            facts.skill_dir_error = Some(code);
            checks.push(
                Check::new("skill_dir", CheckState::Blocked, code).fix(
                    "Pass --skill-dir with the Fleet Watch data folder, or set FW_SKILL_DIR.",
                ),
            );
            None
        }
    };
    let (config_check, config, t3) = config_check::check_config(inputs, root.as_deref(), &mut facts);
    checks.push(config_check);
    checks.push(config_check::check_providers(config.as_ref(), &mut facts));
    checks.push(checks::check_daemon(root.as_deref(), inputs, &mut facts));
    checks.push(local_api::check_local_api(root.as_deref(), probe_writable));
    checks.push(context_precedence::check_context_precedence(
        root.as_deref(),
        inputs,
    ));
    checks.push(onboarding::check_onboarding(root.as_deref()));
    checks.extend(checks::check_binaries(root.as_deref(), inputs, &mut facts));
    if probe_writable {
        checks.push(checks::check_state_dir(root.as_deref()));
    }
    (checks, facts, t3)
}

fn summary_of(checks: &[Check]) -> Value {
    let mut pass = 0usize;
    let mut warn = 0usize;
    let mut fail = 0usize;
    let mut unknown = 0usize;
    for check in checks {
        match check.state {
            CheckState::Ok => pass += 1,
            CheckState::Warn => warn += 1,
            CheckState::Blocked => fail += 1,
            CheckState::Unknown => unknown += 1,
        }
    }
    json!({
        "pass": pass,
        "warn": warn,
        "fail": fail,
        "unknown": unknown,
    })
}

fn outcome_of(checks: &[Check]) -> &'static str {
    if checks.iter().any(Check::blocking) {
        "blocked"
    } else if checks.iter().any(|c| c.state != CheckState::Ok) {
        "degraded"
    } else {
        "ready"
    }
}

fn mode_str(t3: Option<bool>) -> Value {
    match t3 {
        Some(true) => json!("t3_integrated"),
        Some(false) => json!("standalone"),
        None => Value::Null,
    }
}

fn binary_found(facts: &types::Facts, label: &str) -> bool {
    facts
        .binaries
        .iter()
        .any(|(l, found)| *l == label && *found)
}

fn capabilities_of(facts: &types::Facts) -> Capabilities {
    let saved_status = if let Some(err) = facts.skill_dir_error {
        CapabilityVerdict::blocked(err)
    } else if let Some(verdict) = &facts.saved_status {
        verdict.clone()
    } else {
        CapabilityVerdict::unknown("saved_status_unchecked")
    };

    let native_mcp = if let Some(err) = facts.skill_dir_error {
        CapabilityVerdict::blocked(err)
    } else if !binary_found(facts, "fw-mcp") {
        CapabilityVerdict::blocked("fw-mcp_missing")
    } else {
        match facts.mcp_registration {
            types::McpRegistration::Rust => CapabilityVerdict::ready(ready::REASON_OK),
            types::McpRegistration::NonRust => CapabilityVerdict::blocked("mcp_engine_not_rust"),
            types::McpRegistration::Unknown(reason) => CapabilityVerdict::unknown(reason),
        }
    };

    Capabilities {
        saved_status,
        native_mcp,
    }
}

pub fn run_doctor(inputs: &DoctorInputs) -> DoctorOutcome {
    let (checks, facts, t3) = gather(inputs, true);
    let observed_at = inputs.now.to_rfc3339();
    let outcome = outcome_of(&checks);
    let ok = outcome != "blocked";
    let capabilities = capabilities_of(&facts);
    let doc = json!({
        "schema": DOCTOR_SCHEMA,
        "schema_version": DOCTOR_SCHEMA_VERSION,
        "ok": ok,
        "outcome": outcome,
        "mode": mode_str(t3),
        "architecture": fw_core::windows_host::architecture(),
        "checked_at": observed_at,
        "summary": summary_of(&checks),
        "capabilities": {
            "saved_status": capabilities.saved_status.to_json(),
            "native_mcp": capabilities.native_mcp.to_json(),
        },
        "checks": checks.iter().map(|c| c.to_json(&observed_at)).collect::<Vec<_>>(),
    });
    let text_output = crate::doctor_format::format_doctor_text(outcome, &checks, &capabilities);
    DoctorOutcome {
        exit_code: crate::output::doctor_exit(&checks, ok),
        json_output: doc,
        text_output,
    }
}
