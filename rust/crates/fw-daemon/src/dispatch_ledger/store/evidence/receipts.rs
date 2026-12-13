//! Validation of verifier receipts and their bound sidecars.

use super::{
    BoundReceiptExpectations, DispatchLedgerError, FULL_GIT_SHA256_CHARS,
    GATE_SIDECAR_SCHEMA_VERSION, VALID_GATE_SUITES, canonical_github_repo, is_full_sha,
    is_valid_gate_slot, sha_matches,
};
use serde_json::Value;
use std::collections::BTreeMap;

/// Full CORE verifier lane name (matches `gate_receipt.FULL_CORE`).
const FULL_CORE_LANE: &str = "full_core";
/// Recognized fast CORE verifier lane names (matches `gate_receipt.FAST_CORE_COMMANDS`).
const FAST_CORE_LANES: [&str; 3] = ["fast_desktop", "fast_rust", "fast_docs"];

fn parse_suite_counts(obj: &serde_json::Map<String, Value>) -> Option<(u64, u64, u64)> {
    let ran = obj.get("ran").and_then(Value::as_u64)?;
    let failed = obj.get("failed").and_then(Value::as_u64)?;
    let skipped = obj.get("skipped").and_then(Value::as_u64)?;
    (skipped <= ran).then_some((ran, failed, skipped))
}

pub(super) fn validate_passed_receipt(
    receipt_val: &Value,
    required_suite: &str,
) -> Result<String, DispatchLedgerError> {
    let Some(obj) = receipt_val.as_object() else {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    };
    let Some(head) = obj
        .get("head")
        .and_then(Value::as_str)
        .filter(|h| is_full_sha(h))
    else {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    };
    if obj.get("dirty").and_then(Value::as_bool) != Some(false) {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    if obj.get("status").and_then(Value::as_str) != Some("passed") {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    if let Some(caches) = obj.get("new_bytecode_caches")
        && caches.as_array().is_none_or(|a| !a.is_empty())
    {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    if let Some(files) = obj.get("new_bytecode_files")
        && files.as_array().is_none_or(|a| !a.is_empty())
    {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    if let Some(err) = obj.get("bytecode_scan_error")
        && !err.is_null()
    {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    let Some(selected_arr) = obj.get("selected_suites").and_then(Value::as_array) else {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    };
    if selected_arr.is_empty() {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    let mut selected_set = std::collections::BTreeSet::new();
    for item in selected_arr {
        let Some(suite) = item.as_str() else {
            return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
        };
        if !VALID_GATE_SUITES.contains(&suite) || !selected_set.insert(suite) {
            return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
        }
    }
    if !selected_set.contains(required_suite) {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }

    if let Some(lane_val) = obj.get("core_lane") {
        let Some(lane) = lane_val.as_str() else {
            return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
        };
        if lane == FULL_CORE_LANE {
            if !selected_set.contains("core") {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            }
            if let Some(count_val) = obj.get("changed_path_count")
                && !count_val.is_null()
                && count_val.as_u64().is_none()
            {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            }
        } else if FAST_CORE_LANES.contains(&lane) {
            if selected_arr.len() != 1 || selected_arr[0].as_str() != Some("core") {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            }
            let count_ok = obj
                .get("changed_path_count")
                .and_then(Value::as_u64)
                .is_some_and(|n| n > 0);
            let base_ok = obj
                .get("core_pr_base")
                .and_then(Value::as_str)
                .is_some_and(is_full_sha);
            let head_ok = obj
                .get("core_pr_head")
                .and_then(Value::as_str)
                .is_some_and(is_full_sha);
            if !count_ok || !base_ok || !head_ok {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            }
        } else {
            return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
        }
    }

    let Some(suites_obj) = obj.get("suites").and_then(Value::as_object) else {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    };
    let Some((ran, failed, skipped)) = suites_obj
        .get(required_suite)
        .and_then(Value::as_object)
        .and_then(parse_suite_counts)
    else {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    };
    if failed != 0 || ran.saturating_sub(skipped) == 0 {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }

    if let Some(modules_val) = obj.get("modules") {
        let Some(modules) = modules_val.as_array() else {
            return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
        };
        let mut recomputed: BTreeMap<&str, (u64, u64, u64)> =
            selected_set.iter().map(|&s| (s, (0, 0, 0))).collect();
        for module in modules {
            let Some(m_obj) = module.as_object() else {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            };
            let Some(m_suite) = m_obj.get("suite").and_then(Value::as_str) else {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            };
            if !selected_set.contains(m_suite) {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            }
            if m_obj.get("status").and_then(Value::as_str) != Some("passed") {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            }
            let Some((m_ran, m_failed, m_skipped)) = parse_suite_counts(m_obj) else {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            };
            if m_failed != 0 {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            }
            let Some(entry) = recomputed.get_mut(m_suite) else {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            };
            let Some(next_ran) = entry.0.checked_add(m_ran) else {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            };
            let Some(next_failed) = entry.1.checked_add(m_failed) else {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            };
            let Some(next_skipped) = entry.2.checked_add(m_skipped) else {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            };
            *entry = (next_ran, next_failed, next_skipped);
        }
        for (&suite, &expected_totals) in &recomputed {
            let Some(declared) = suites_obj
                .get(suite)
                .and_then(Value::as_object)
                .and_then(parse_suite_counts)
            else {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            };
            if declared != expected_totals {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            }
        }
    }

    Ok(head.to_ascii_lowercase())
}

pub(super) fn validate_bound_sidecar(
    sidecar_val: &Value,
    receipt_val: &Value,
    expect: &BoundReceiptExpectations<'_>,
) -> Result<(), DispatchLedgerError> {
    let Some(sidecar) = sidecar_val.as_object() else {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    };
    // Legacy verdict fields carried by every gate_receipt sidecar.
    let verdict_ok = sidecar.get("status").and_then(Value::as_str) == Some("complete")
        && sidecar.get("receipt_status").and_then(Value::as_str) == Some("passed")
        && sidecar.get("dirty").and_then(Value::as_bool) == Some(false)
        && sidecar.get("error").is_none_or(Value::is_null)
        && sidecar
            .get("head")
            .and_then(Value::as_str)
            .is_some_and(|h| h.eq_ignore_ascii_case(expect.receipt_head));
    if !verdict_ok {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }

    // Strict versioned binding (no legacy sidecars).
    if sidecar.get("schema_version").and_then(Value::as_u64) != Some(GATE_SIDECAR_SCHEMA_VERSION) {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    let Some(sidecar_digest) = sidecar.get("receipt_sha256").and_then(Value::as_str) else {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    };
    if sidecar_digest.len() != FULL_GIT_SHA256_CHARS
        || !sidecar_digest.bytes().all(|b| b.is_ascii_hexdigit())
        || !sidecar_digest.eq_ignore_ascii_case(expect.expected_digest)
    {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    let Some(sidecar_repo) = sidecar
        .get("repo")
        .and_then(Value::as_str)
        .and_then(canonical_github_repo)
    else {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    };
    if !sidecar_repo.eq_ignore_ascii_case(&expect.cfg.github_repo) {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    if sidecar.get("pr").and_then(Value::as_u64) != Some(expect.pr) {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    let Some(sidecar_pr_head) = sidecar
        .get("pr_head")
        .and_then(Value::as_str)
        .filter(|h| is_full_sha(h))
    else {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    };
    if !sha_matches(sidecar_pr_head, expect.pr_head) {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    let Some(sidecar_base) = sidecar
        .get("tested_base")
        .and_then(Value::as_str)
        .filter(|b| is_full_sha(b))
    else {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    };
    if !sha_matches(sidecar_base, expect.entry_base) {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    let Some(sidecar_merge) = sidecar
        .get("tested_merge")
        .and_then(Value::as_str)
        .filter(|m| is_full_sha(m))
    else {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    };
    if !sidecar_merge.eq_ignore_ascii_case(expect.receipt_head)
        || !sha_matches(sidecar_merge, expect.entry_merge)
    {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    let Some(sidecar_slot) = sidecar
        .get("slot")
        .and_then(Value::as_str)
        .filter(|s| is_valid_gate_slot(s))
    else {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    };
    if sidecar_slot != expect.entry_slot
        || expect.cfg.slots.get(sidecar_slot).map(String::as_str) != Some(expect.required_suite)
    {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    let Some(req_scope) = sidecar
        .get("required_suite_scope")
        .and_then(Value::as_object)
    else {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    };
    let scope_suites = req_scope.get("suites").and_then(Value::as_array);
    let scope_complete = req_scope.get("complete").and_then(Value::as_bool);
    if req_scope.len() != 2
        || scope_complete != Some(true)
        || scope_suites
            .is_none_or(|arr| arr.len() != 1 || arr[0].as_str() != Some(expect.required_suite))
    {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }

    let receipt_lane = receipt_val
        .get("core_lane")
        .and_then(Value::as_str)
        .unwrap_or(FULL_CORE_LANE);
    if FAST_CORE_LANES.contains(&receipt_lane) {
        let Some(changed_path_count) = receipt_val
            .get("changed_path_count")
            .and_then(Value::as_u64)
            .filter(|&n| n > 0)
        else {
            return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
        };
        let core_base_ok = receipt_val
            .get("core_pr_base")
            .and_then(Value::as_str)
            .is_some_and(|b| b.eq_ignore_ascii_case(sidecar_base));
        let core_head_ok = receipt_val
            .get("core_pr_head")
            .and_then(Value::as_str)
            .is_some_and(|h| h.eq_ignore_ascii_case(sidecar_pr_head));
        let Some(sidecar_scope) = sidecar.get("suite_scope").and_then(Value::as_object) else {
            return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
        };
        let scope_selected_ok = sidecar_scope
            .get("selected_suites")
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.len() == 1 && arr[0].as_str() == Some("core"));
        let scope_kind_ok = sidecar_scope.get("kind").and_then(Value::as_str) == Some("fast_core");
        let scope_changed_gui_ok =
            sidecar_scope.get("changed_gui").and_then(Value::as_bool) == Some(false);
        let scope_lane_ok =
            sidecar_scope.get("core_lane").and_then(Value::as_str) == Some(receipt_lane);
        let scope_count_ok = sidecar_scope
            .get("changed_path_count")
            .and_then(Value::as_u64)
            == Some(changed_path_count);
        let scope_base_ok = sidecar_scope
            .get("core_pr_base")
            .and_then(Value::as_str)
            .is_some_and(|b| b.eq_ignore_ascii_case(sidecar_base));
        let scope_head_ok = sidecar_scope
            .get("core_pr_head")
            .and_then(Value::as_str)
            .is_some_and(|h| h.eq_ignore_ascii_case(sidecar_pr_head));
        let scope_modules_ok = match receipt_val.get("modules").and_then(Value::as_array) {
            Some(modules) => sidecar_scope
                .get("module_counts")
                .and_then(Value::as_object)
                .is_some_and(|mc| {
                    mc.len() == 1
                        && mc.get("core").and_then(Value::as_u64) == Some(modules.len() as u64)
                }),
            None => sidecar_scope
                .get("module_counts")
                .and_then(Value::as_object)
                .is_none_or(|mc| {
                    mc.len() == 1
                        && mc
                            .get("core")
                            .and_then(Value::as_u64)
                            .is_some_and(|n| n > 0)
                }),
        };
        if !core_base_ok
            || !core_head_ok
            || !scope_selected_ok
            || !scope_kind_ok
            || !scope_changed_gui_ok
            || !scope_lane_ok
            || !scope_count_ok
            || !scope_base_ok
            || !scope_head_ok
            || !scope_modules_ok
        {
            return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
        }
    } else if sidecar
        .get("suite_scope")
        .and_then(Value::as_object)
        .and_then(|s| s.get("kind"))
        .and_then(Value::as_str)
        == Some("fast_core")
    {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }

    Ok(())
}
