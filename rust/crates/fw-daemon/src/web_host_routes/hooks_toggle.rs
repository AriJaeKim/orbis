//! Hook status, configuration, guard overlays and custom declarations.
//!
//! `modules` lists only the guard overlays the Safety tab can switch. `registry`
//! covers every `fw-hook-shim` mode from [`fw_hooks::registry`] and reports
//! configured, enabled, registered and observed separately; a signal the daemon
//! has not observed is `null` (unknown), never `false`.

use super::hooks_config::{
    HOOK_LIMITS, HookConfigRequest, lock_for_edit, merge_config, parse_edit, read_object,
};
use super::hooks_custom::CustomHooksStore;
use super::*;
use fw_core::child_checkpoint::module_threshold;
use fw_hooks::registry::{self as hook_registry, Client, ConfigSource, HookKind, HookMode};
use std::collections::BTreeSet;

/// Strict allowlist of hook identifiers accepted by `POST /api/hooks/toggle`.
pub const ALLOWED_HOOK_NAMES: &[&str] = &[
    fw_hooks::guards::BRANCHES,
    fw_hooks::guards::PATHS,
    fw_hooks::guards::COMMANDS,
    fw_hooks::prompt_cache_guard::MODULE_NAME,
    fw_hooks::surgical_read_guard::MODULE_NAME,
    fw_hooks::write_security_scan::MODULE_NAME,
];
/// Only supported `hooks_toggles.json` schema.
const TOGGLES_SCHEMA_VERSION: u8 = 1;
/// JSON nesting allowed in `hooks_toggles.json`.
const TOGGLES_MAX_DEPTH: usize = 16;
/// JSON nesting allowed in a `POST /api/hooks/toggle` body.
const TOGGLE_BODY_MAX_DEPTH: usize = 8;
/// Upper bound on one client hook registration file read for `registered` (2 MB).
const MAX_HOST_FILE_BYTES: usize = 2_000_000;
/// JSON nesting allowed in a client hook registration file.
const HOST_FILE_MAX_DEPTH: usize = 64;

/// Validate a hook identifier against the strict Safety tab allowlist (no traversal/control chars).
#[must_use]
pub fn is_valid_hook_name(hook: &str) -> bool {
    !hook.is_empty()
        && !hook.contains("..")
        && !hook.contains('/')
        && !hook.contains('\\')
        && hook.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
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

/// One registry entry: capabilities plus independently reported state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookModeStatus {
    pub key: String,
    pub label: String,
    pub desc: String,
    pub kind: HookKind,
    pub config_source: ConfigSource,
    pub config_schema: String,
    /// True only for guard overlays accepted by `POST /api/hooks/toggle`.
    pub toggleable: bool,
    /// Client name to the events registered for it.
    pub supported_events: BTreeMap<String, Vec<String>>,
    /// Settings present (or none required); `null` when the config is unreadable or unknown.
    pub configured: Option<bool>,
    /// Would act if invoked; `null` when global enablement is unknown.
    pub enabled: Option<bool>,
    /// Found in a scanned client file; `null` when no client file was scanned.
    pub registered: Option<bool>,
    /// Seen running; `null` (unknown) whenever no invocation was observed.
    pub observed: Option<bool>,
    pub last_observed: Option<String>,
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
    /// Every shim mode, reported even when no guard configuration exists.
    #[serde(default)]
    pub registry: Vec<HookModeStatus>,
}

impl HooksStatusReport {
    #[must_use]
    pub fn unavailable() -> Self {
        Self::default()
    }
}

/// Host-side evidence the daemon may not hold; absent fields stay unknown.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookSignals {
    /// Module name to registered events, from scanned client files.
    pub registered: Option<BTreeMap<String, BTreeSet<String>>>,
    /// Module name to last observed invocation time.
    pub observed: BTreeMap<String, String>,
}

fn split_command_tokens(command: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for ch in command.chars() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => current.push(ch),
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch.is_whitespace() => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            None => current.push(ch),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn is_shim_binary(token: &str) -> bool {
    let base = token
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(token)
        .to_ascii_lowercase();
    base.strip_suffix(".exe").unwrap_or(&base) == hook_registry::SHIM_BINARY
}

fn parse_shim_module(command: &str) -> Option<String> {
    let mut tokens = split_command_tokens(command.trim()).into_iter();
    if !is_shim_binary(&tokens.next()?) {
        return None;
    }
    let (name, _) = fw_hooks::cli::parse_cli(tokens.map(Into::into))?;
    hook_registry::find(&name).map(|_| name)
}

/// Collect `fw-hook-shim --module` registrations from one client hook document.
#[must_use]
pub fn registered_modules(doc: &Value) -> BTreeMap<String, BTreeSet<String>> {
    let mut found: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut record = |event: &str, command: Option<&str>| {
        if let Some(name) = command.and_then(parse_shim_module) {
            found.entry(name).or_default().insert(event.to_owned());
        }
    };
    record(
        hook_registry::STATUS_LINE,
        doc[hook_registry::STATUS_LINE]["command"].as_str(),
    );
    let packs = doc.as_object().into_iter().flatten().filter_map(|(name, pack)| {
        if name.starts_with("fleet-watch:")
            && pack.get("enabled").is_none_or(|flag| flag.as_bool() == Some(true))
        {
            pack.as_object()
        } else {
            None
        }
    });
    for (event, groups) in doc["hooks"].as_object().into_iter().chain(packs).flatten() {
        for group in groups.as_array().into_iter().flatten() {
            record(event, group["command"].as_str());
            for entry in group["hooks"].as_array().into_iter().flatten() {
                record(event, entry["command"].as_str());
            }
        }
    }
    found
}

/// Scan client hook files; unreadable or missing files contribute nothing, and
/// `None` means no file was scanned (registration unknown).
#[must_use]
pub fn read_host_registrations(files: &[PathBuf]) -> Option<BTreeMap<String, BTreeSet<String>>> {
    let mut merged: Option<BTreeMap<String, BTreeSet<String>>> = None;
    for path in files {
        let Ok(true) = regular_exists_no_follow(path) else {
            continue;
        };
        let Ok(bytes) = storage_read(path, MAX_HOST_FILE_BYTES) else {
            continue;
        };
        let limits = Limits {
            max_bytes: MAX_HOST_FILE_BYTES,
            max_depth: HOST_FILE_MAX_DEPTH,
        };
        let Ok(doc) = parse_strict(&bytes, limits) else {
            continue;
        };
        let merged = merged.get_or_insert_with(BTreeMap::new);
        for (name, events) in registered_modules(&doc) {
            merged.entry(name).or_default().extend(events);
        }
    }
    merged
}

/// The client hook files `fleet-watch hooks install` writes, resolved like the installer.
#[must_use]
pub fn host_registration_files(
    home: Option<&Path>,
    var: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Vec<PathBuf> {
    Client::ALL
        .into_iter()
        .filter_map(|client| client.host_file_path(home, &var))
        .collect()
}

/// Registration evidence from this host's client hook files.
#[must_use]
pub fn probe_host_signals() -> HookSignals {
    let home = std::env::home_dir();
    let files = host_registration_files(home.as_deref(), |key| std::env::var_os(key));
    HookSignals {
        registered: read_host_registrations(&files),
        ..HookSignals::default()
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
            max_depth: TOGGLES_MAX_DEPTH,
        },
    )
    .map_err(|_| invalid("invalid hooks_toggles.json"))?;
    let mut state: HooksTogglesFile =
        serde_json::from_value(parsed).map_err(|_| invalid("malformed hooks_toggles.json"))?;
    if state.schema_version != TOGGLES_SCHEMA_VERSION {
        return Err(invalid("unsupported hooks_toggles schema_version"));
    }
    // Ignore switches persisted by releases that still shipped these handlers.
    state.hooks.remove("auto_clear");
    state.hooks.remove("auto_restore");
    // These modules read their own opt-in settings, never the guard overlay.
    for mode in &hook_registry::HOOK_MODES {
        if mode.kind == HookKind::Independent {
            state.hooks.remove(mode.name);
        }
    }
    if !state.hooks.keys().all(|k| is_valid_hook_name(k)) {
        return Err(invalid("invalid hook key in hooks_toggles.json"));
    }
    Ok(Some(state))
}

fn read_config_doc(fw: &Path, name: &str) -> io::Result<Option<Value>> {
    let Some(doc) = read_object(&fw.join(name), HOOK_LIMITS)? else {
        return Ok(None);
    };
    let module_ok = |key: &str| {
        doc["modules"]
            .get(key)
            .is_none_or(|m| m.is_object() && m.get("enabled").is_none_or(Value::is_boolean))
    };
    if doc.get("enabled").is_some_and(|v| !v.is_boolean())
        || doc.get("modules").is_some_and(|v| !v.is_object())
        || !ALLOWED_HOOK_NAMES.iter().all(|name| module_ok(name))
    {
        return Err(invalid("malformed hook configuration"));
    }
    Ok(Some(doc))
}

fn existing_fw_dir(fw: &Path) -> io::Result<bool> {
    match validate_dir_path(fw) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

// Prefer the canonical file `fleet-watch hooks install` points guards at, then the
// dedicated guard file. A client can explicitly point the shim at a different file,
// so this is only a configuration view.
pub(super) fn guard_baseline(fw: &Path) -> io::Result<Option<Value>> {
    if !existing_fw_dir(fw)? {
        return Ok(None);
    }
    for name in [
        hook_registry::CANONICAL_CONFIG_FILE,
        hook_registry::GUARD_CONFIG_FILE,
    ] {
        if let Some(doc) = read_config_doc(fw, name)? {
            return Ok(Some(doc));
        }
    }
    Ok(None)
}

/// The canonical `hooks-config.json` that opt-in hooks read; `Some(None)` when absent.
fn canonical_config(fw: Option<&Path>) -> io::Result<Option<Option<Value>>> {
    let Some(fw) = fw else {
        return Ok(None);
    };
    if !existing_fw_dir(fw)? {
        return Ok(Some(None));
    }
    read_config_doc(fw, hook_registry::CANONICAL_CONFIG_FILE).map(Some)
}

struct StatusInputs<'a> {
    /// False when the guard configuration could not be read: guard state is unknown.
    config_known: bool,
    baseline: Option<&'a Value>,
    overlay: Option<&'a HooksTogglesFile>,
    canonical: Option<Option<&'a Value>>,
    signals: &'a HookSignals,
}

fn guard_switch(inputs: &StatusInputs, key: &str) -> Option<bool> {
    inputs
        .overlay
        .and_then(|state| state.hooks.get(key).copied())
        .or_else(|| inputs.baseline?["modules"][key]["enabled"].as_bool())
}

fn mode_status(mode: &HookMode, inputs: &StatusInputs) -> HookModeStatus {
    let key = mode.name;
    let (configured, enabled) = match mode.config {
        ConfigSource::GuardOverlay if !inputs.config_known => (None, None),
        ConfigSource::GuardOverlay => {
            let global = inputs.baseline.map(|doc| doc["enabled"] == true);
            let switch = guard_switch(inputs, key);
            let configured = inputs
                .baseline
                .is_some_and(|d| d["modules"][key].is_object())
                || switch.is_some();
            let enabled = global.map(|g| g && switch == Some(true));
            (Some(configured), enabled)
        }
        ConfigSource::OptIn => match inputs.canonical {
            None => (None, None),
            Some(None) => (Some(false), Some(false)),
            Some(Some(doc)) => (
                Some(doc["modules"][key].is_object()),
                Some(doc["enabled"] == true && doc["modules"][key]["enabled"] == true),
            ),
        },
        ConfigSource::SkillState => (Some(true), Some(true)),
    };
    let last_observed = inputs.signals.observed.get(key).cloned();
    HookModeStatus {
        key: key.to_owned(),
        label: mode.label.to_owned(),
        desc: mode.desc.to_owned(),
        kind: mode.kind,
        config_source: mode.config,
        config_schema: mode.config_schema.to_owned(),
        toggleable: is_valid_hook_name(key),
        supported_events: Client::ALL
            .into_iter()
            .filter(|c| mode.supports(*c))
            .map(|c| {
                let events = mode.supported_events(c).into_iter().map(str::to_owned);
                (c.name().to_owned(), events.collect())
            })
            .collect(),
        configured,
        enabled,
        registered: inputs
            .signals
            .registered
            .as_ref()
            .map(|found| found.contains_key(key)),
        observed: last_observed.is_some().then_some(true),
        last_observed,
    }
}

/// Report guard preferences separately from global enablement and host activity,
/// probing this host's client hook files for registrations.
#[must_use]
pub fn read_hooks_status(daemon_dir: Option<&Path>, fw_dir: Option<&Path>) -> HooksStatusReport {
    read_hooks_status_with(daemon_dir, fw_dir, &probe_host_signals())
}

/// Fill the full registry and host summary into a guard report.
fn with_registry(report: HooksStatusReport, inputs: &StatusInputs) -> HooksStatusReport {
    let registry: Vec<_> = hook_registry::HOOK_MODES
        .iter()
        .map(|m| mode_status(m, inputs))
        .collect();
    let registered = registry.iter().any(|m| m.registered == Some(true));
    HooksStatusReport {
        host_registered: inputs.signals.registered.as_ref().map(|_| registered),
        last_invocation: inputs.signals.observed.values().max().cloned(),
        registry,
        ..report
    }
}

type ConfigState = (
    Option<Value>,
    Option<Option<Value>>,
    Option<HooksTogglesFile>,
);

fn read_config_state(daemon_dir: Option<&Path>, fw_dir: Option<&Path>) -> io::Result<ConfigState> {
    let baseline = fw_dir.map(guard_baseline).transpose()?.flatten();
    let canonical = canonical_config(fw_dir)?;
    let overlay = daemon_dir
        .map(|dir| {
            validate_dir_path(dir)?;
            read_hooks_toggles_file(&dir.join(HOOKS_TOGGLES_FILE_NAME))
        })
        .transpose()?
        .flatten();
    Ok((baseline, canonical, overlay))
}

/// [`read_hooks_status`] with explicit host registration and observation evidence.
#[must_use]
pub fn read_hooks_status_with(
    daemon_dir: Option<&Path>,
    fw_dir: Option<&Path>,
    signals: &HookSignals,
) -> HooksStatusReport {
    let Ok((baseline, canonical, overlay)) = read_config_state(daemon_dir, fw_dir) else {
        // Unreadable configuration: guards unavailable, independent hooks still listed.
        let unknown = StatusInputs {
            config_known: false,
            baseline: None,
            overlay: None,
            canonical: None,
            signals,
        };
        return with_registry(HooksStatusReport::unavailable(), &unknown);
    };
    let inputs = StatusInputs {
        config_known: true,
        baseline: baseline.as_ref(),
        overlay: overlay.as_ref(),
        canonical: canonical.as_ref().map(Option::as_ref),
        signals,
    };
    // `guard_baseline` already falls back to the dedicated guard file.
    if baseline.is_none() && overlay.is_none() {
        return with_registry(HooksStatusReport::unavailable(), &inputs);
    }
    let modules: Vec<_> = hook_registry::HOOK_MODES
        .iter()
        .filter(|m| m.kind == HookKind::GuardOverlay)
        .map(|m| HookModuleStatus {
            key: m.name.to_owned(),
            label: m.label.to_owned(),
            desc: m.desc.to_owned(),
            enabled: guard_switch(&inputs, m.name).unwrap_or(false),
        })
        .collect();
    let report = HooksStatusReport {
        available: true,
        enabled: baseline.as_ref().map(|doc| doc["enabled"] == true),
        selected_count: Some(modules.iter().filter(|m| m.enabled).count()),
        total_count: modules.len(),
        modules,
        ..HooksStatusReport::default()
    };
    with_registry(report, &inputs)
}

/// Persist only the selected mode's settings, under the same sidecar lock as pacing edits.
pub(crate) fn respond_hooks_config(
    query: Option<&str>,
    body: &[u8],
    skill_dir: Option<&Path>,
    fw_dir: Option<&Path>,
) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let mut req: HookConfigRequest = match parse_edit(body) {
        Ok(req) => req,
        Err(response) => return response,
    };
    if req.config.get("enabled").is_some_and(|v| !v.is_boolean())
        || (req.hook == "usage_statusline"
            && req
                .config
                .get("meter_refresh_s")
                .is_some_and(|v| v.as_f64().is_none_or(|n| n < 0.0)))
    {
        return error(400, "invalid_request");
    }
    let skill_key = match req.hook.as_str() {
        "usage_hook" => Some(fw_hooks::inject::CONFIG_KEY),
        "auto_refill" => Some(crate::slot_refill_publisher::CONFIG_KEY),
        "dispatch_gate_hook" => Some(fw_hooks::team_gate::CONFIG_KEY),
        "usage_statusline" => Some("usage_statusline"),
        "guard_commands"
        | "guard_paths"
        | "guard_protected_branches"
        | "prompt_cache_guard"
        | "surgical_read_guard"
        | "write_security_scan"
        | "rag_inject"
        | "lesson_prompt_inject"
        | "handoff_snapshot"
        | "child_checkpoint" => None,
        _ => return error(400, "invalid_hook"),
    };
    let (dir, filename) = if skill_key.is_some() {
        (skill_dir.or(fw_dir), "config.json")
    } else {
        (fw_dir.or(skill_dir), hook_registry::CANONICAL_CONFIG_FILE)
    };
    let Some(dir) = dir else {
        return error(503, "hooks_config_unavailable");
    };
    let path = dir.join(filename);
    if validate_dir_path(dir).is_err() {
        return error(503, "hooks_config_unavailable");
    }
    let Ok(_lock) = lock_for_edit(&path) else {
        return error(503, "hooks_config_unavailable");
    };
    let Ok((doc, limits)) = merge_config(dir, &path, skill_key, &mut req) else {
        return error(503, "hooks_config_unavailable");
    };
    if req.hook == "auto_refill" && fw_hooks::auto_refill::policy(&doc).is_none() {
        return error(400, "invalid_hook_config");
    }
    if is_valid_hook_name(&req.hook) && fw_hooks::guards::config(&doc, &req.hook).is_err() {
        return error(400, "invalid_hook_config");
    }
    // The hook turns itself off on a bad threshold, so refuse to save one.
    if req.hook == fw_hooks::child_checkpoint::MODULE_NAME
        && module_threshold(&doc["modules"][&req.hook]).is_none()
    {
        return error(400, "invalid_hook_config");
    }
    let Ok(mut encoded) = serde_json::to_vec_pretty(&doc) else {
        return error(500, "hooks_write_failed");
    };
    encoded.push(b'\n');
    if encoded.len() > limits.max_bytes {
        return error(413, "payload_too_large");
    }
    if parse_strict(&encoded, limits).is_err() {
        return error(400, "invalid_request");
    }
    if atomic(&path, &encoded, None).is_err() {
        return error(500, "hooks_write_failed");
    }
    json_response(
        200,
        &json!({"schema_version": SCHEMA_VERSION, "ok": true, "hook": req.hook}),
    )
}

/// Create or list daemon-local declarations, without registering commands with a host.
pub(crate) fn respond_hooks_custom(
    method: &str,
    query: Option<&str>,
    body: &[u8],
    daemon_dir: Option<&Path>,
) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let Some(dir) = daemon_dir.filter(|dir| validate_dir_path(dir).is_ok()) else {
        return error(503, "custom_hooks_unavailable");
    };
    let store = CustomHooksStore::new(dir);
    if matches!(method, "GET" | "HEAD") {
        return store.list();
    }
    match parse_edit(body) {
        Ok(hook) => store.create(hook),
        Err(response) => response,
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
            max_depth: TOGGLE_BODY_MAX_DEPTH,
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
            schema_version: TOGGLES_SCHEMA_VERSION,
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

#[cfg(test)]
#[path = "hooks_toggle_tests.rs"]
mod tests;

#[test]
fn hook_edits_use_consumer_directories_and_preserve_valid_ram_ceiling() {
    use crate::storage::tests::TempDir;
    let skill = TempDir::new("hook-skill");
    let fw = TempDir::new("hook-fw");
    let write = |hook: &str, config: Value| {
        let body = serde_json::to_vec(&json!({"hook":hook,"config":config})).unwrap();
        respond_hooks_config(None, &body, Some(skill.path()), Some(fw.path())).status
    };
    assert_eq!(write("guard_commands", json!({"enabled":true})), 200);
    assert!(fw.path().join("hooks-config.json").exists());
    assert!(!skill.path().join("hooks-config.json").exists());
    let path = skill.path().join("config.json");
    for ceiling in [1, 100, 65] {
        assert_eq!(write("auto_refill", json!({"max_ram_pct":ceiling})), 200);
    }
    assert!(!fw.path().join("config.json").exists());
    let saved = std::fs::read(&path).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&saved).unwrap()["slot_refill"]["max_ram_pct"],
        65
    );
    for patch in [
        json!({"max_ram_pct":"80"}),
        json!({"max_ram_pct":0.9}),
        json!({"max_ram_pct":101}),
        json!({"max_heavy_local":false}),
        json!({"max_ram_percent":99}),
    ] {
        assert_eq!(write("auto_refill", patch), 400);
        assert_eq!(std::fs::read(&path).unwrap(), saved);
    }
}
