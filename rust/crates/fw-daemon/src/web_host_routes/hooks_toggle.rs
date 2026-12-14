//! Hook module status and the `POST /api/hooks/toggle` overlay store.

use super::*;

/// Strict allowlist of hook identifiers accepted by `POST /api/hooks/toggle`.
pub const ALLOWED_HOOK_NAMES: &[&str] = &[
    "guard_protected_branches",
    "guard_paths",
    "guard_commands",
    fw_hooks::prompt_cache_guard::MODULE_NAME,
    fw_hooks::surgical_read_guard::MODULE_NAME,
];

pub(super) const HOOK_METADATA: &[(&str, &str, &str)] = &[
    (
        "guard_protected_branches",
        "Protected Branch Guard",
        "Checks configured branches and tools",
    ),
    ("guard_paths", "Path Guard", "Checks configured path rules"),
    ("guard_commands", "Command Guard", "Checks configured command rules"),
    (
        fw_hooks::prompt_cache_guard::MODULE_NAME,
        "Prompt Cache Guard",
        "Flags prefix edits and idle cache risk",
    ),
    (
        fw_hooks::surgical_read_guard::MODULE_NAME,
        "Surgical Read Guard",
        "Suggests ranges for large file reads",
    ),
];

/// Validate a hook identifier against the strict Safety tab allowlist (no traversal/control chars).
#[must_use]
pub fn is_valid_hook_name(hook: &str) -> bool {
    !hook.is_empty()
        && !hook.contains("..")
        && !hook.contains('/')
        && !hook.contains('\\')
        && hook
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b == b'_')
        && ALLOWED_HOOK_NAMES.contains(&hook)
}

/// JSON payload accepted by `POST /api/hooks/toggle`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookToggleRequest {
    #[serde(alias = "key")]
    pub hook: String,
    pub enabled: bool,
}

/// Persisted representation of `<daemon_dir>/hooks_toggles.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HooksTogglesFile {
    schema_version: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    updated_at: Option<String>,
    hooks: BTreeMap<String, bool>,
}

/// Single hook module status projected into `/api/live` and `POST /api/hooks/toggle`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookModuleStatus {
    pub key: String,
    pub label: String,
    pub desc: String,
    pub enabled: bool,
}

/// Live Safety tab hook summary projected into `/v1/live` and `/api/live`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HooksStatusReport {
    pub available: bool,
    pub enabled: Option<bool>,
    /// Switch selections only. The host chooses the config and registers events.
    pub selected_count: Option<usize>,
    pub active_count: Option<usize>,
    pub host_registered: Option<bool>,
    pub last_invocation: Option<String>,
    pub total_count: usize,
    pub modules: Vec<HookModuleStatus>,
}

impl HooksStatusReport {
    #[must_use]
    pub fn unavailable() -> Self {
        Self::default()
    }
}

pub(super) fn hooks_toggles_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

pub(super) fn read_hooks_toggles_file(path: &Path) -> io::Result<Option<HooksTogglesFile>> {
    if !regular_exists_no_follow(path)? {
        return Ok(None);
    }
    let bytes = storage_read(path, MAX_HOOKS_TOGGLES_FILE_BYTES)?;
    let parsed = parse_strict(
        &bytes,
        Limits {
            max_bytes: MAX_HOOKS_TOGGLES_FILE_BYTES,
            max_depth: 16,
        },
    )
    .map_err(|_| invalid("invalid hooks_toggles.json"))?;
    let mut state: HooksTogglesFile = serde_json::from_value(parsed)
        .map_err(|_| invalid("malformed hooks_toggles.json"))?;
    if state.schema_version != 1 {
        return Err(invalid("unsupported hooks_toggles schema_version"));
    }
    // Ignore switches persisted by releases that still shipped these handlers.
    state.hooks.remove("auto_clear");
    state.hooks.remove("auto_restore");
    // These modules read their own opt-in settings, never the guard overlay.
    state.hooks.remove("handoff_snapshot");
    state.hooks.remove("lesson_prompt_inject");
    if !state.hooks.keys().all(|k| is_valid_hook_name(k)) {
        return Err(invalid("invalid hook key in hooks_toggles.json"));
    }
    Ok(Some(state))
}

// Prefer the dedicated guard file for display. A client can explicitly
// point the shim at a different file, so this is only a configuration view.
pub(super) fn guard_baseline(fw: &Path) -> io::Result<Option<Value>> {
    match validate_dir_path(fw) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    }
    for name in ["hooks-guard-config.json", "hooks-config.json"] {
        let path = fw.join(name);
        if !regular_exists_no_follow(&path)? {
            continue;
        }
        let bytes = storage_read(&path, MAX_HOOKS_CONFIG_FILE_BYTES)?;
        let doc = parse_strict(
            &bytes,
            Limits {
                max_bytes: MAX_HOOKS_CONFIG_FILE_BYTES,
                max_depth: 32,
            },
        )
        .map_err(|_| invalid("invalid hook configuration"))?;
        if !doc.is_object()
            || doc.get("enabled").is_some_and(|v| !v.is_boolean())
            || doc.get("modules").is_some_and(|v| !v.is_object())
            || ALLOWED_HOOK_NAMES.iter().any(|key| {
                doc["modules"].get(*key).is_some_and(|m| {
                    !m.is_object() || m.get("enabled").is_some_and(|v| !v.is_boolean())
                })
            })
        {
            return Err(invalid("malformed hook configuration"));
        }
        return Ok(Some(doc));
    }
    Ok(None)
}

/// Report guard preferences separately from global enablement and host activity.
#[must_use]
pub fn read_hooks_status(
    daemon_dir: Option<&Path>,
    fw_dir: Option<&Path>,
) -> HooksStatusReport {
    let Ok(baseline) = fw_dir.map(guard_baseline).transpose() else {
        return HooksStatusReport::unavailable();
    };
    let baseline = baseline.flatten();
    let Ok(overlay) = daemon_dir
        .map(|dir| {
            validate_dir_path(dir)?;
            read_hooks_toggles_file(&dir.join(HOOKS_TOGGLES_FILE_NAME))
        })
        .transpose()
    else {
        return HooksStatusReport::unavailable();
    };
    let overlay = overlay.flatten();
    if baseline.is_none() && overlay.is_none() {
        return HooksStatusReport::unavailable();
    }
    let global_enabled = baseline.as_ref().map(|doc| doc["enabled"] == true);
    let mut modules = Vec::with_capacity(HOOK_METADATA.len());
    for &(key, label, desc) in HOOK_METADATA {
        let enabled = overlay
            .as_ref()
            .and_then(|state| state.hooks.get(key).copied())
            .or_else(|| baseline.as_ref()?["modules"][key]["enabled"].as_bool())
            .unwrap_or(false);
        modules.push(HookModuleStatus {
            key: key.to_owned(),
            label: label.to_owned(),
            desc: desc.to_owned(),
            enabled,
        });
    }
    let selected_count = modules.iter().filter(|m| m.enabled).count();
    let total_count = modules.len();
    HooksStatusReport {
        available: true,
        enabled: global_enabled,
        selected_count: Some(selected_count),
        total_count,
        modules,
        ..HooksStatusReport::default()
    }
}

/// Handle `POST /api/hooks/toggle`.
///
/// Persists `{ hook: <safe_id>, enabled: <bool> }` atomically into
/// `<daemon_dir>/hooks_toggles.json`, rejecting invalid hook IDs, path traversal,
/// symlinks/reparse points, and corrupt existing store files fail-closed.
pub(crate) fn respond_hooks_toggle(
    query: Option<&str>,
    body: &[u8],
    daemon_dir: Option<&Path>,
    fw_dir: Option<&Path>,
    now: DateTime<Utc>,
) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    if body.is_empty() {
        return error(400, "empty_body");
    }
    if body.len() > MAX_HOOKS_TOGGLE_BODY_BYTES {
        return error(413, "payload_too_large");
    }
    let parsed = match parse_strict(
        body,
        Limits {
            max_bytes: MAX_HOOKS_TOGGLE_BODY_BYTES,
            max_depth: 8,
        },
    ) {
        Ok(v) => v,
        Err(_) => return error(400, "invalid_json"),
    };
    let req: HookToggleRequest = match serde_json::from_value(parsed) {
        Ok(v) => v,
        Err(_) => return error(400, "invalid_request"),
    };
    if !is_valid_hook_name(&req.hook) {
        return error(400, "invalid_hook");
    }
    let Some(dir) = daemon_dir else {
        return error(503, "hooks_toggles_unavailable");
    };
    if validate_dir_path(dir).is_err() {
        return error(503, "hooks_toggles_unavailable");
    }

    let _guard = hooks_toggles_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let store_path = dir.join(HOOKS_TOGGLES_FILE_NAME);
    if verify_parent_no_reparse(&store_path).is_err() {
        return error(503, "hooks_toggles_unavailable");
    }
    let mut state = match read_hooks_toggles_file(&store_path) {
        Ok(Some(existing)) => existing,
        Ok(None) => HooksTogglesFile {
            schema_version: 1,
            updated_at: None,
            hooks: BTreeMap::new(),
        },
        Err(_) => return error(503, "hooks_toggles_unavailable"),
    };

    state.updated_at = Some(now.to_rfc3339());
    state.hooks.insert(req.hook.clone(), req.enabled);

    let mut encoded = match serde_json::to_vec_pretty(&state) {
        Ok(bytes) => bytes,
        Err(_) => return error(500, "hooks_write_failed"),
    };
    encoded.push(b'\n');
    if atomic(&store_path, &encoded, None).is_err() {
        return error(500, "hooks_write_failed");
    }

    let hooks_status = read_hooks_status(Some(dir), fw_dir);
    json_response(
        200,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "ok": true,
            "hook": req.hook,
            "key": req.hook,
            "enabled": req.enabled,
            "hooks": hooks_status,
            "toggles": state.hooks,
        }),
    )
}
