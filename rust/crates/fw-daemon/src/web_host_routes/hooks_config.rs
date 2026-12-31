//! Bounded hook edits and consumer-specific configuration sections.
use super::*;
use fw_core::storage::{SidecarLock, lock_sidecar};

const CONFIG_MAX_DEPTH: usize = 32;
pub(super) fn read_object(path: &Path, limits: Limits) -> io::Result<Option<Value>> {
    if !regular_exists_no_follow(path)? {
        return Ok(None);
    }
    let bytes = storage_read(path, limits.max_bytes)?;
    let doc = fw_core::json::parse_config(&bytes, limits)
        .map_err(|_| invalid("invalid hook configuration"))?;
    if !doc.is_object() {
        return Err(invalid("expected configuration object"));
    }
    Ok(Some(doc))
}

pub(super) const HOOK_LIMITS: Limits = Limits {
    max_bytes: MAX_HOOKS_CONFIG_FILE_BYTES,
    max_depth: CONFIG_MAX_DEPTH,
};

// Match the daemon's other config.json writers.
const LOCK_WAIT: Duration = Duration::from_millis(500);
const LOCK_POLL: Duration = Duration::from_millis(25);

pub(super) fn lock_for_edit(path: &Path) -> io::Result<SidecarLock> {
    verify_parent_no_reparse(path)?;
    lock_sidecar(&path.with_extension("json.lock"), LOCK_WAIT, LOCK_POLL)
}

// Serde structs can also deserialize from positional arrays. These APIs accept only objects.
pub(super) fn parse_edit<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, Response> {
    let value: Value = crate::http::parse_json_body_with_limit(body, MAX_HOOKS_EDIT_BODY_BYTES)?;
    if !value.is_object() {
        return Err(error(400, "invalid_request"));
    }
    serde_json::from_value(value).map_err(|_| error(400, "invalid_request"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HookConfigRequest {
    pub(super) hook: String,
    pub(super) config: Map<String, Value>,
}

fn object_field<'a>(doc: &'a mut Value, key: &str) -> io::Result<&'a mut Value> {
    let obj = doc
        .as_object_mut()
        .ok_or_else(|| invalid("invalid configuration"))?;
    let field = obj.entry(key).or_insert_with(|| json!({}));
    if !field.is_object() {
        return Err(invalid("invalid hook settings"));
    }
    Ok(field)
}

pub(super) fn merge_config(
    dir: &Path,
    path: &Path,
    skill_key: Option<&str>,
    req: &mut HookConfigRequest,
) -> io::Result<(Value, Limits)> {
    let (mut doc, limits) = if skill_key.is_some() {
        let limits = Limits {
            max_bytes: fw_hooks::inject::CONFIG_MAX_BYTES,
            ..Limits::default()
        };
        (
            read_object(path, limits)?.unwrap_or_else(|| json!({})),
            limits,
        )
    } else {
        // Creating the canonical file must not mask a legacy guard baseline.
        (
            guard_baseline(dir)?.unwrap_or_else(|| json!({"enabled": true})),
            HOOK_LIMITS,
        )
    };
    // This shim reads only the refresh interval from the shared config root.
    if req.hook == "usage_statusline"
        && let Some(seconds) = req.config.remove("meter_refresh_s")
    {
        doc["meter_refresh_s"] = seconds;
    }
    let target = match skill_key {
        Some(key) => object_field(&mut doc, key)?,
        None => object_field(object_field(&mut doc, "modules")?, &req.hook)?,
    };
    let fields = target
        .as_object_mut()
        .ok_or_else(|| invalid("invalid hook settings"))?;
    if fields.get("enabled").is_some_and(|v| !v.is_boolean()) {
        return Err(invalid("invalid hook switch"));
    }
    fields.append(&mut req.config);
    Ok((doc, limits))
}
