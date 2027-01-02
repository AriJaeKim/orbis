use std::collections::BTreeSet;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::types::{ConfigState, DoctorInputs, DoctorOutcome, Facts};
use super::{
    BASE_COMPONENT, DOCTOR_SCHEMA_VERSION, OPTIONAL, PLAN_SCHEMA, binary_found, gather, mode_str,
    outcome_of,
};
use crate::json_strict;
use crate::providers::AuthMode;
use crate::redact;

/// Parse `--select watcher,mcp`: comma-separated names from [`OPTIONAL`], no duplicates.
pub fn parse_selection(raw: &str) -> Result<Vec<String>, String> {
    let mut seen = BTreeSet::new();
    for part in raw.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        if !OPTIONAL.contains(&part) {
            return Err(format!(
                "--select: unknown component {:?} (expected any of: {})",
                redact::scrub(part, None),
                OPTIONAL.join(", ")
            ));
        }
        if !seen.insert(part.to_owned()) {
            return Err(format!("--select: duplicate component {part:?}"));
        }
    }
    // Canonical order so equal choices always hash and print the same.
    Ok(OPTIONAL
        .iter()
        .filter(|name| seen.contains(**name))
        .map(|name| (*name).to_owned())
        .collect())
}

fn step(id: &str, component: &str, action: &str, reason: &str, extra: Value) -> Value {
    let changes = if action == "none" { "none" } else { "host_setup" };
    let mut row = json!({
        "id": id,
        "component": component,
        "action": action,
        "reason": reason,
        "changes": changes,
        "requires_confirmation": action != "none",
    });
    if let (Value::Object(row_map), Value::Object(extra)) = (&mut row, extra) {
        row_map.extend(extra);
    }
    row
}

pub(super) fn plan_steps(facts: &Facts, selected: &[String]) -> Vec<Value> {
    let mut steps = Vec::new();
    match facts.config_state {
        ConfigState::Valid => {
            steps.push(step("config", "config", "none", "config_valid", json!({})));
        }
        ConfigState::MissingDefaults => steps.push(step(
            "config",
            "config",
            "create_config_from_example",
            "config_missing_defaults_apply",
            json!({}),
        )),
        ConfigState::Invalid => steps.push(step(
            "config",
            "config",
            "repair_config",
            "config_invalid",
            json!({}),
        )),
    }
    for p in &facts.providers {
        if !p.enabled {
            steps.push(step(
                &format!("provider:{}", p.id),
                "provider",
                "none",
                "provider_disabled",
                json!({"provider": p.id, "auth_mode": p.auth_mode.as_str(), "protocol": p.protocol}),
            ));
            continue;
        }
        let (action, reason) = match (p.auth_mode, p.auth) {
            (AuthMode::ApiKey, "missing") => ("set_auth_env_var", "provider_auth_missing"),
            (AuthMode::ApiKey, _) => ("none", "provider_auth_present"),
            (AuthMode::Subscription, _) => {
                ("verify_subscription_login", "subscription_login_unverified")
            }
            (AuthMode::Local, _) => ("none", "local_no_auth"),
        };
        steps.push(step(
            &format!("provider:{}", p.id),
            "provider",
            action,
            reason,
            json!({
                "provider": p.id,
                "auth_mode": p.auth_mode.as_str(),
                "protocol": p.protocol,
                "auth_env_var": p.api_key_env,
            }),
        ));
    }
    steps.push(step(
        BASE_COMPONENT,
        BASE_COMPONENT,
        "none",
        "base_component",
        json!({}),
    ));
    for name in OPTIONAL {
        if !selected.iter().any(|s| s == name) {
            continue;
        }
        let (binary, ready, ready_reason, action) = match name {
            "watcher" => (
                Some("fw-daemon"),
                facts.snapshot_ready,
                "daemon_snapshot_fresh",
                "register_daemon_service",
            ),
            "advisory_hooks" => (
                Some("fw-hooks"),
                facts.hooks_engine_rust,
                "hooks_registered_rust",
                "register_hooks",
            ),
            "statusline" => (Some("fw-hooks"), false, "", "register_statusline"),
            "mcp" => (
                Some("fw-mcp"),
                facts.mcp_engine_rust,
                "mcp_registered_rust",
                "register_mcp_server",
            ),
            _ => (None, false, "", "enable_collaboration"),
        };
        if let Some(bin) = binary {
            if !binary_found(facts, bin) {
                steps.push(step(
                    &format!("install:{bin}"),
                    name,
                    "install_native_binary",
                    &format!("{bin}_missing"),
                    json!({"binary": bin}),
                ));
            }
        }
        if ready {
            steps.push(step(name, name, "none", ready_reason, json!({})));
        } else {
            steps.push(step(
                name,
                name,
                action,
                "selected_not_configured",
                json!({"binary": binary}),
            ));
        }
    }
    steps
}

pub fn run_plan(inputs: &DoctorInputs) -> DoctorOutcome {
    // Planning never probes writability: --plan performs no host writes at all.
    let (checks, facts, t3) = gather(inputs, false);
    let selected_opt: Vec<String> = inputs.selected.clone().unwrap_or_default();
    let mut selected = vec![BASE_COMPONENT.to_owned()];
    selected.extend(selected_opt.iter().cloned());
    let available: Vec<&str> = OPTIONAL
        .iter()
        .copied()
        .filter(|name| match *name {
            "watcher" => binary_found(&facts, "fw-daemon"),
            "advisory_hooks" | "statusline" => binary_found(&facts, "fw-hooks"),
            "mcp" => binary_found(&facts, "fw-mcp"),
            _ => true,
        })
        .collect();
    let steps = plan_steps(&facts, &selected_opt);
    let plannable = facts.config_state != ConfigState::Invalid;
    let state = if plannable { "preview_only" } else { "blocked" };
    let hash_payload = json!({
        "schema": PLAN_SCHEMA,
        "selected": selected,
        "steps": steps,
        "mode": mode_str(t3),
    });
    let digest = json_strict::to_canonical_json_bytes(&hash_payload)
        .map(|bytes| hex::encode(Sha256::digest(&bytes)))
        .unwrap_or_default();
    let doc = json!({
        "schema": PLAN_SCHEMA,
        "schema_version": DOCTOR_SCHEMA_VERSION,
        "ok": plannable,
        "state": state,
        "mutates": false,
        "requires_confirmation": true,
        "mode": mode_str(t3),
        "selected": selected,
        "available": available,
        "doctor_outcome": outcome_of(&checks),
        "steps": steps,
        "input_hash": digest,
        "checked_at": inputs.now.to_rfc3339(),
    });
    let mut lines = vec![format!(
        "setup plan ({state}, nothing changed): selected {}",
        doc["selected"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default()
    )];
    for s in doc["steps"].as_array().into_iter().flatten() {
        lines.push(format!(
            "  - {}: {} ({})",
            s["id"].as_str().unwrap_or(""),
            s["action"].as_str().unwrap_or(""),
            s["reason"].as_str().unwrap_or("")
        ));
    }
    lines.push(format!("  input_hash {digest}"));
    DoctorOutcome {
        exit_code: if plannable {
            crate::EXIT_OK
        } else {
            crate::EXIT_INVALID_ARGS
        },
        json_output: doc,
        text_output: lines.join("\n"),
    }
}
