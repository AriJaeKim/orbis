//! Built-in and configured Definition-of-Done checklists.

use super::validation::has_control_char;
use super::{
    DispatchLedgerError, DodProfile, MAX_DOD_ITEM_CHARS, MAX_DOD_ITEMS_PER_PROFILE,
    MAX_DOD_PROFILES, validate_dod_profile_name,
};
use crate::ports::redaction::redact_text;
use serde_json::Value;
use std::collections::BTreeMap;

/// Built-in default DoD profile checklists (parity with `usage-ledger/scripts/dod_profiles.py`).
const DEFAULT_DOD_FW_PR: [&str; 6] = [
    "Open a draft PR from your own worktree.",
    "Include Human and AI sections and a standalone, non-empty `Callers checked:` line.",
    "Verify Hosted Smoke PASS at the exact PR head.",
    "Get two independent blind reviews at that exact head.",
    "Get a bound CORE `gate_queue` PASS receipt for that exact head.",
    "Follow the repository's merge procedure after the reviews and receipt are in.",
];

const DEFAULT_DOD_FW_INSTALL: [&str; 7] = [
    "Verify a clean default branch and a clean, detached installation checkout at the intended revision.",
    "Record the rollback revision and hash the pre-install backup, including the active task XML and excluding `daemon.lock`.",
    "Run the headless installer with `--with-collab`.",
    "Verify `--check --json` exits 0.",
    "Verify installed `collab_mcp` file parity and a successful import.",
    "Verify the running `pythonw` process has window handle 0.",
    "Verify `workflow_audit` exits 0.",
];

const DEFAULT_DOD_BLIND_REVIEW: [&str; 3] = [
    "Inspect the diff blind at the exact head before reading prior reviews.",
    "Run targeted local tests and record the results.",
    "Post ACCEPT or REVISE at that head, with severity and `file:line` for each finding.",
];

const DEFAULT_DOD_RESEARCH_SPEC: [&str; 2] = [
    "Investigate read-only, without edits or a PR.",
    "Post concise findings or a spec to the collaboration channel and tag the designated reviewer.",
];

/// Return the built-in default Fleet Watch DoD profiles.
#[must_use]
pub fn default_dod_profiles() -> BTreeMap<String, DodProfile> {
    let mut map = BTreeMap::new();
    map.insert(
        "fw_pr".to_owned(),
        DodProfile {
            checklist: DEFAULT_DOD_FW_PR.iter().map(|s| (*s).to_owned()).collect(),
        },
    );
    map.insert(
        "fw_install".to_owned(),
        DodProfile {
            checklist: DEFAULT_DOD_FW_INSTALL
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
        },
    );
    map.insert(
        "blind_review".to_owned(),
        DodProfile {
            checklist: DEFAULT_DOD_BLIND_REVIEW
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
        },
    );
    map.insert(
        "research_spec".to_owned(),
        DodProfile {
            checklist: DEFAULT_DOD_RESEARCH_SPEC
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
        },
    );
    map
}

/// Resolve and strictly validate `dod_profiles` from a decoded Fleet Watch config JSON value.
pub fn resolve_dod_profiles(
    config: &Value,
) -> Result<BTreeMap<String, DodProfile>, DispatchLedgerError> {
    let Some(obj) = config.as_object() else {
        return Err(DispatchLedgerError::InvalidInput("invalid_dod_config"));
    };
    let mut profiles = default_dod_profiles();
    let Some(raw_overrides) = obj.get("dod_profiles") else {
        return Ok(profiles);
    };
    let Some(overrides) = raw_overrides.as_object() else {
        return Err(DispatchLedgerError::InvalidInput("invalid_dod_profiles"));
    };
    if overrides.len() > MAX_DOD_PROFILES {
        return Err(DispatchLedgerError::InvalidInput("too_many_dod_profiles"));
    }
    for (name, profile_val) in overrides {
        if !validate_dod_profile_name(name) {
            return Err(DispatchLedgerError::InvalidInput(
                "invalid_dod_profile_name",
            ));
        }
        let Some(profile_obj) = profile_val.as_object() else {
            return Err(DispatchLedgerError::InvalidInput("invalid_dod_profile"));
        };
        if profile_obj.len() != 1 || !profile_obj.contains_key("checklist") {
            return Err(DispatchLedgerError::InvalidInput("invalid_dod_profile"));
        }
        let Some(items_val) = profile_obj.get("checklist").and_then(Value::as_array) else {
            return Err(DispatchLedgerError::InvalidInput("invalid_dod_checklist"));
        };
        if items_val.is_empty() || items_val.len() > MAX_DOD_ITEMS_PER_PROFILE {
            return Err(DispatchLedgerError::InvalidInput("invalid_dod_checklist"));
        }
        let mut checklist = Vec::with_capacity(items_val.len());
        for item_val in items_val {
            let Some(item_str) = item_val.as_str() else {
                return Err(DispatchLedgerError::InvalidInput("invalid_dod_item"));
            };
            if item_str.contains('\n') || item_str.contains('\r') || has_control_char(item_str) {
                return Err(DispatchLedgerError::InvalidInput("invalid_dod_item"));
            }
            let trimmed = item_str.trim();
            if trimmed.is_empty() || trimmed.chars().count() > MAX_DOD_ITEM_CHARS {
                return Err(DispatchLedgerError::InvalidInput("invalid_dod_item"));
            }
            checklist.push(redact_text(trimmed));
        }
        profiles.insert(name.clone(), DodProfile { checklist });
    }
    Ok(profiles)
}

/// Format a resolved DoD profile as a pasteable Markdown checklist block.
#[must_use]
pub fn format_dod_markdown(name: &str, profile: &DodProfile) -> String {
    let mut lines = Vec::with_capacity(profile.checklist.len() + 2);
    lines.push(format!("**Definition of done (`{name}`)**"));
    lines.push(String::new());
    for item in &profile.checklist {
        lines.push(format!("- [ ] {item}"));
    }
    lines.join("\n")
}
