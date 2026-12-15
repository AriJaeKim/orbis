//! Hook module status and the `POST /api/hooks/toggle` overlay store.
//!
//! `modules` lists only the guard overlays the Safety tab can switch. `registry`
//! covers every `fw-hook-shim` mode from [`fw_hooks::registry`] and reports
//! configured, enabled, registered and observed separately; a signal the daemon
//! has not observed is `null` (unknown), never `false`.

use super::*;
use fw_hooks::registry::{self as hook_registry, Client, ConfigSource, HookKind, HookMode};
use std::collections::BTreeSet;

/// Strict allowlist of hook identifiers accepted by `POST /api/hooks/toggle`.
pub const ALLOWED_HOOK_NAMES: &[&str] = &[
    fw_hooks::guards::BRANCHES,
    fw_hooks::guards::PATHS,
    fw_hooks::guards::COMMANDS,
    fw_hooks::prompt_cache_guard::MODULE_NAME,
    fw_hooks::surgical_read_guard::MODULE_NAME,
];
/// Only supported `hooks_toggles.json` schema.
const TOGGLES_SCHEMA_VERSION: u8 = 1;
/// JSON nesting allowed in `hooks_toggles.json`.
const TOGGLES_MAX_DEPTH: usize = 16;
/// JSON nesting allowed in `hooks-config.json` / `hooks-guard-config.json`.
const CONFIG_MAX_DEPTH: usize = 32;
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

/// Collect `fw-hook-shim --module` registrations from one client hook document.
#[must_use]
pub fn registered_modules(doc: &Value) -> BTreeMap<String, BTreeSet<String>> {
    let mut found: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut record = |event: &str, command: Option<&str>| {
        let Some(rest) = command.and_then(|c| {
            c.strip_prefix(hook_registry::SHIM_BINARY)?
                .strip_prefix(" --module ")
        }) else {
            return;
        };
        let name = rest.split(' ').next().unwrap_or_default();
        if hook_registry::find(name).is_some() {
            found
                .entry(name.to_owned())
                .or_default()
                .insert(event.to_owned());
        }
    };
    record(
        hook_registry::STATUS_LINE,
        doc[hook_registry::STATUS_LINE]["command"].as_str(),
    );
    for (event, groups) in doc["hooks"].as_object().into_iter().flatten() {
        for group in groups.as_array().into_iter().flatten() {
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
    let path = fw.join(name);
    if !regular_exists_no_follow(&path)? {
        return Ok(None);
    }
    let bytes = storage_read(&path, MAX_HOOKS_CONFIG_FILE_BYTES)?;
    let doc = parse_strict(
        &bytes,
        Limits {
            max_bytes: MAX_HOOKS_CONFIG_FILE_BYTES,
            max_depth: CONFIG_MAX_DEPTH,
        },
    )
    .map_err(|_| invalid("invalid hook configuration"))?;
    let module_ok = |key: &str| {
        doc["modules"]
            .get(key)
            .is_none_or(|m| m.is_object() && m.get("enabled").is_none_or(Value::is_boolean))
    };
    if !doc.is_object()
        || doc.get("enabled").is_some_and(|v| !v.is_boolean())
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
mod tests {
    use super::*;
    use fw_hooks::registry::{HOOK_MODE_COUNT, PRE_TOOL_USE, STATUS_LINE, USER_PROMPT_SUBMIT};
    use std::fs;

    const OBSERVED_AT: &str = "2026-12-15T01:02:03Z";

    fn scratch(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "fw-hooks-registry-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn entry<'a>(report: &'a HooksStatusReport, key: &str) -> &'a HookModeStatus {
        report.registry.iter().find(|m| m.key == key).unwrap()
    }

    fn write_config(fw: &Path) {
        let doc = json!({"enabled":true,"modules":{
            "guard_paths":{"enabled":true},
            "rag_inject":{"enabled":true},
            "handoff_snapshot":{"enabled":false}
        }});
        fs::write(
            fw.join(hook_registry::CANONICAL_CONFIG_FILE),
            doc.to_string(),
        )
        .unwrap();
    }

    #[test]
    fn hooks_toggle_allowlist_matches_registry_guard_overlays() {
        let guards: Vec<_> = hook_registry::guard_overlay_names().collect();
        assert_eq!(guards, ALLOWED_HOOK_NAMES);
        let independent = hook_registry::HOOK_MODES
            .iter()
            .filter(|m| m.kind == HookKind::Independent);
        for mode in independent {
            assert!(!is_valid_hook_name(mode.name), "{}", mode.name);
            let body = json!({"hook":mode.name,"enabled":true}).to_string();
            let response = respond_hooks_toggle(None, body.as_bytes(), None, None, Utc::now());
            assert_eq!(response.status, 400);
        }
    }

    #[test]
    fn hooks_toggle_registry_reports_every_mode_with_unknown_signals() {
        let fw = scratch("modes");
        write_config(&fw);
        let report = read_hooks_status_with(None, Some(&fw), &HookSignals::default());
        assert!(report.available);
        assert_eq!(report.registry.len(), HOOK_MODE_COUNT);
        assert_eq!(report.total_count, ALLOWED_HOOK_NAMES.len());
        assert_eq!(report.modules.len(), ALLOWED_HOOK_NAMES.len());
        let paths = entry(&report, "guard_paths");
        assert_eq!((paths.configured, paths.enabled), (Some(true), Some(true)));
        let commands = entry(&report, "guard_commands");
        assert_eq!(
            (commands.configured, commands.enabled),
            (Some(false), Some(false))
        );
        let rag = entry(&report, "rag_inject");
        assert_eq!((rag.configured, rag.enabled), (Some(true), Some(true)));
        let handoff = entry(&report, "handoff_snapshot");
        assert_eq!(
            (handoff.configured, handoff.enabled),
            (Some(true), Some(false))
        );
        let lesson = entry(&report, "lesson_prompt_inject");
        assert_eq!(
            (lesson.configured, lesson.enabled),
            (Some(false), Some(false))
        );
        let usage = entry(&report, "usage_hook");
        assert_eq!((usage.configured, usage.enabled), (Some(true), Some(true)));
        assert_eq!(usage.config_source, ConfigSource::SkillState);
        for mode in &report.registry {
            assert_eq!(mode.registered, None, "{}", mode.key);
            assert_eq!((mode.observed, mode.last_observed.as_deref()), (None, None));
            assert_eq!(mode.toggleable, mode.kind == HookKind::GuardOverlay);
        }
        let status = entry(&report, "usage_statusline");
        assert_eq!(
            status.supported_events,
            BTreeMap::from([("claude".to_owned(), vec![STATUS_LINE.to_owned()])])
        );
        assert_eq!(
            entry(&report, "prompt_cache_guard").supported_events["codex"],
            [PRE_TOOL_USE, USER_PROMPT_SUBMIT]
        );
        let encoded = serde_json::to_value(&report).unwrap();
        assert_eq!(encoded["registry"][0]["registered"], Value::Null);
        assert_eq!(encoded["registry"][0]["kind"], "guard_overlay");
        assert_eq!(report.host_registered, None);
        let _ = fs::remove_dir_all(fw);
    }

    #[test]
    fn hooks_toggle_overlay_and_host_signals_are_reported_separately() {
        let fw = scratch("signals");
        write_config(&fw);
        let daemon = fw.join(hook_registry::DAEMON_DIR_NAME);
        fs::create_dir(&daemon).unwrap();
        fs::write(
            daemon.join(HOOKS_TOGGLES_FILE_NAME),
            br#"{"schema_version":1,"hooks":{"guard_paths":false,"rag_inject":true}}"#,
        )
        .unwrap();
        let signals = HookSignals {
            registered: Some(BTreeMap::from([(
                "usage_hook".to_owned(),
                BTreeSet::from([USER_PROMPT_SUBMIT.to_owned()]),
            )])),
            observed: BTreeMap::from([("usage_hook".to_owned(), OBSERVED_AT.to_owned())]),
        };
        let report = read_hooks_status_with(Some(&daemon), Some(&fw), &signals);
        let paths = entry(&report, "guard_paths");
        assert_eq!((paths.configured, paths.enabled), (Some(true), Some(false)));
        assert_eq!(entry(&report, "rag_inject").enabled, Some(true));
        let usage = entry(&report, "usage_hook");
        assert_eq!((usage.registered, usage.observed), (Some(true), Some(true)));
        assert_eq!(usage.last_observed.as_deref(), Some(OBSERVED_AT));
        let rag = entry(&report, "rag_inject");
        assert_eq!((rag.registered, rag.observed), (Some(false), None));
        assert_eq!(report.host_registered, Some(true));
        assert_eq!(report.last_invocation.as_deref(), Some(OBSERVED_AT));
        let _ = fs::remove_dir_all(fw);
    }

    #[test]
    fn hooks_toggle_registered_modules_scans_installer_output() {
        let fw = scratch("hosts");
        let doc = json!({
            "statusLine":{"type":"command","command":"fw-hook-shim --module usage_statusline --skill-dir \"/s\""},
            "hooks":{
                "PreToolUse":[{"hooks":[
                    {"type":"command","command":"fw-hook-shim --module guard_paths --config \"/s/hooks-config.json\""},
                    {"type":"command","command":"other-tool --module guard_commands"}
                ]}],
                "UserPromptSubmit":[{"hooks":[
                    {"type":"command","command":"fw-hook-shim --module prompt_cache_guard --config \"/s/hooks-config.json\""},
                    {"type":"command","command":"fw-hook-shim --module not_a_mode --skill-dir \"/s\""}
                ]}]
            }
        });
        let found = registered_modules(&doc);
        assert_eq!(
            found.keys().map(String::as_str).collect::<Vec<_>>(),
            ["guard_paths", "prompt_cache_guard", "usage_statusline"]
        );
        assert!(found["usage_statusline"].contains(STATUS_LINE));
        let file = fw.join("settings.json");
        fs::write(&file, doc.to_string()).unwrap();
        let merged = read_host_registrations(&[file, fw.join("missing.json")]);
        assert_eq!(merged, Some(found));
        assert_eq!(read_host_registrations(&[fw.join("missing.json")]), None);
        let _ = fs::remove_dir_all(fw);
    }

    #[test]
    fn hooks_toggle_status_prefers_the_installer_config_over_the_guard_file() {
        let fw = scratch("priority");
        let guard_file = json!({"enabled":false,"modules":{"guard_commands":{"enabled":true}}});
        fs::write(
            fw.join(hook_registry::GUARD_CONFIG_FILE),
            guard_file.to_string(),
        )
        .unwrap();
        write_config(&fw);
        let report = read_hooks_status_with(None, Some(&fw), &HookSignals::default());
        assert_eq!(report.enabled, Some(true));
        assert_eq!(entry(&report, "guard_paths").enabled, Some(true));
        assert_eq!(entry(&report, "guard_commands").configured, Some(false));
        fs::remove_file(fw.join(hook_registry::CANONICAL_CONFIG_FILE)).unwrap();
        let fallback = read_hooks_status_with(None, Some(&fw), &HookSignals::default());
        assert_eq!(fallback.enabled, Some(false));
        assert_eq!(entry(&fallback, "guard_commands").configured, Some(true));
        let _ = fs::remove_dir_all(fw);
    }

    #[test]
    fn hooks_toggle_registry_survives_missing_or_unreadable_guard_config() {
        let fw = scratch("no-guard");
        let home = fw.join("home");
        let files = host_registration_files(Some(&home), |_| None);
        assert_eq!(files.len(), 3);
        assert_eq!(
            read_hooks_status_with(None, Some(&fw), &HookSignals::default()).host_registered,
            None
        );
        fs::create_dir_all(home.join(".claude")).unwrap();
        let cmd = "fw-hook-shim --module usage_hook --skill-dir \"/s\"";
        let doc = json!({"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":cmd}]}]}});
        fs::write(&files[0], doc.to_string()).unwrap();
        let signals = HookSignals {
            registered: read_host_registrations(&files),
            ..HookSignals::default()
        };
        for corrupt in [false, true] {
            if corrupt {
                fs::write(fw.join(hook_registry::CANONICAL_CONFIG_FILE), b"{").unwrap();
            }
            let report = read_hooks_status_with(None, Some(&fw), &signals);
            assert!(!report.available && report.modules.is_empty());
            assert_eq!(report.registry.len(), HOOK_MODE_COUNT);
            assert_eq!(report.host_registered, Some(true));
            assert_eq!(entry(&report, "usage_hook").registered, Some(true));
            assert_eq!(entry(&report, "rag_inject").registered, Some(false));
            let guard = entry(&report, "guard_paths");
            let known = (!corrupt).then_some(false);
            assert_eq!((guard.configured, guard.enabled), (known, None));
        }
        // Production callers probe the host instead of reporting `null`.
        assert_eq!(
            read_hooks_status(None, Some(&fw)).registry.len(),
            HOOK_MODE_COUNT
        );
        let _ = fs::remove_dir_all(fw);
    }
}
