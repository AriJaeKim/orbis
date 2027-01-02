//! Colab controls, the Home cockpit reads and project memory. Ids and bodies mirror the daemon's rules,
//! narrowed to what the window sends.

use fw_core::project_memory::{
    CATEGORIES, MAX_CONTENT_BYTES, MAX_EVIDENCE_BYTES, MAX_KEY_BYTES, SHA1_LENGTH, SHA256_LENGTH,
};
use serde_json::Value;

pub(super) const COLAB_STATUS: &str = "/v1/colab/status";
pub(super) const COLAB_START: &str = "/v1/colab/start";
pub(super) const COLAB_STOP: &str = "/v1/colab/stop";
pub(super) const COLAB_SETTINGS: &str = "/v1/colab/settings";
pub(super) const LIVE: &str = "/v1/live";
pub(super) const LOCAL_LLM_STATUS: &str = "/v1/local-llm/status";
pub(super) const MEMORIES: &str = "/v1/projects/{id}/memory";
pub(super) const MEMORY: &str = "/v1/projects/{id}/memory/{memory_id}";

const TIERS: &[&str] = &["t4", "l4", "a100", "g4", "h100"];
/// The daemon's body limit for project memory writes.
pub(super) const MAX_MEMORY_BODY_BYTES: usize = 32 * 1024;
/// The same budget the browser gives a Colab call; the daemon may be waiting on the Colab CLI.
const COLAB_DEADLINE: std::time::Duration = std::time::Duration::from_secs(15);
/// The daemon waits up to five seconds for a fresh snapshot or model probe.
const COCKPIT_DEADLINE: std::time::Duration = std::time::Duration::from_secs(8);

pub(super) fn deadline(route: &str) -> Option<std::time::Duration> {
    match route {
        COLAB_STATUS | COLAB_START | COLAB_STOP | COLAB_SETTINGS => Some(COLAB_DEADLINE),
        LIVE | LOCAL_LLM_STATUS => Some(COCKPIT_DEADLINE),
        _ => None,
    }
}

/// `/v1/projects/{id}/memory`, optionally followed by one memory id. No query and no other segment.
pub(super) fn project_route(pattern: &str, route: &str) -> bool {
    let Some(rest) = route.strip_prefix("/v1/projects/") else { return false };
    let mut parts = rest.split('/');
    let (Some(project), Some("memory")) = (parts.next(), parts.next()) else { return false };
    let memory = parts.next();
    parts.next().is_none()
        && project_id(project)
        && match memory {
            None => pattern == MEMORIES,
            Some(id) => pattern == MEMORY && super::item_id(id),
        }
}

/// The daemon's project id rule: lowercase, and never a Windows device name.
fn project_id(id: &str) -> bool {
    crate::daemon_client::valid_resource_id(id) && !id.bytes().any(|b| b.is_ascii_uppercase())
}

/// The card names a tier and nothing else, so the window cannot pick the project that is billed.
pub(super) fn start(payload: &Value) -> bool {
    payload.as_object().is_some_and(|body| body.len() == 1)
        && payload["tier"].as_str().is_some_and(|tier| TIERS.contains(&tier))
}

/// Only the keep-active switch is writable. Spending caps are not.
pub(super) fn settings_patch(payload: &Value) -> bool {
    payload.as_object().is_some_and(|body| body.len() == 1) && payload["always_active"].is_boolean()
}

fn text(value: &Value, max: usize, multiline: bool) -> bool {
    value.as_str().is_some_and(|s| {
        !s.trim().is_empty()
            && s.len() <= max
            && s.chars().all(|c| !c.is_control() || multiline && matches!(c, '\n' | '\r' | '\t'))
    })
}

pub(super) fn new_memory(payload: &Value) -> bool {
    let Some(body) = payload.as_object() else { return false };
    ["key", "category", "content"].iter().all(|key| body.contains_key(*key))
        && body.iter().all(|(key, value)| match key.as_str() {
            "key" => text(value, MAX_KEY_BYTES, false),
            "category" => value.as_str().is_some_and(|c| CATEGORIES.contains(&c)),
            "content" => text(value, MAX_CONTENT_BYTES, true),
            "evidence_ref" => value.is_null() || text(value, MAX_EVIDENCE_BYTES, false),
            "commit_sha" => {
                value.is_null()
                    || value.as_str().is_some_and(|s| {
                        matches!(s.len(), SHA1_LENGTH | SHA256_LENGTH) && s.bytes().all(|b| b.is_ascii_hexdigit())
                    })
            }
            "pinned" => value.is_boolean(),
            _ => false,
        })
}
