use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};
/// Allowlisted named workspace roots exposed to read-only inspection routes.
#[derive(Debug, Clone, Default)]
pub struct WorkspaceRoots {
    pub(crate) roots: BTreeMap<String, PathBuf>,
    pub(crate) protected_dirs: BTreeSet<String>,
}

impl WorkspaceRoots {
    /// Resolve a requested root name (defaulting to the first configured root when empty).
    pub(crate) fn resolve_root(&self, raw_root: &str) -> Option<(&str, &Path)> {
        let trimmed = raw_root.trim();
        if trimmed.is_empty() {
            self.roots
                .iter()
                .next()
                .map(|(k, v)| (k.as_str(), v.as_path()))
        } else {
            self.roots
                .get_key_value(trimmed)
                .map(|(k, v)| (k.as_str(), v.as_path()))
        }
    }
}
pub(crate) const STORE_LIMIT: usize = 16 * 1024 * 1024;
pub(crate) fn valid_store(rows: &[Value]) -> bool {
    let mut seen = std::collections::HashSet::with_capacity(rows.len());
    rows.iter()
        .all(|p| valid(p) && p["id"].as_str().is_some_and(|id| seen.insert(id)))
}

pub(crate) fn valid(p: &Value) -> bool {
    let id = p["id"].as_str().unwrap_or_default();
    validate_design_id(id).is_ok()
        && validate_thread_id(id).is_ok()
        && p["name"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty() && s.len() <= 320)
        && p.get("priority")
            .is_none_or(|v| v.as_u64().is_some_and(|n| n <= 100))
        && [
            "docs",
            "timeline",
            "queue",
            "rules",
            "prompts",
            "threads",
            "milestones",
            "designDoc",
        ]
        .iter()
        .all(|k| {
            p.get(k)
                .is_none_or(|a| a.as_array().is_some_and(|v| v.iter().all(Value::is_object)))
        })
        && [
            "designText",
            "workspace",
            "goal",
            "orchestrator",
            "mode",
            "status",
            "repoTag",
        ]
        .iter()
        .all(|k| p.get(k).is_none_or(Value::is_string))
        && p.get("matchTerms")
            .is_none_or(|v| v.as_array().is_some_and(|a| a.iter().all(Value::is_string)))
        && ["archived", "pinnedProject", "pinnedOverview"]
            .iter()
            .all(|k| p.get(k).is_none_or(Value::is_boolean))
        && p.get("target").is_none_or(|t| {
            t.is_null()
                || ["provider", "model", "effort"].iter().all(|k| {
                    t[*k].as_str().is_some_and(|s| {
                        !s.trim().is_empty() && s.len() <= 160 && !s.chars().any(char::is_control)
                    })
                })
        })
}
pub const MAX_PROJECT_ID_LEN: usize = 64;
const WINDOWS_RESERVED_NAMES: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];
pub(crate) fn validate_design_id(project_id: &str) -> Result<(), String> {
    if project_id.is_empty() || project_id.len() > MAX_PROJECT_ID_LEN {
        return Err("project_id must be 1..=64 characters".into());
    }
    let bytes = project_id.as_bytes();
    if !(bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit()) {
        return Err("project_id must start with [a-z0-9]".into());
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
    {
        return Err("project_id may only contain [a-z0-9_-]".into());
    }
    if WINDOWS_RESERVED_NAMES.contains(&project_id) {
        return Err("project_id must not be a reserved device name".into());
    }
    Ok(())
}
pub(crate) fn validate_thread_id(project_id: &str) -> Result<(), String> {
    if project_id.is_empty() || project_id.len() > MAX_PROJECT_ID_LEN {
        return Err("project_id must be 1..=64 ASCII characters".into());
    }
    if !project_id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err("project_id may only contain ASCII letters, digits, '.', '_' and '-'".into());
    }
    if project_id == "." || project_id.contains("..") {
        return Err("project_id must not be '.' or contain '..'".into());
    }
    let stem = project_id.split('.').next().unwrap_or(project_id);
    if WINDOWS_RESERVED_NAMES
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
    {
        return Err("project_id must not be a reserved device name".into());
    }
    Ok(())
}
