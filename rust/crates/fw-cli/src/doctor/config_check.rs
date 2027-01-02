use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use super::CONFIG_MAX_BYTES;
use super::types::{Check, CheckState, ConfigState, DoctorInputs, Facts, ProviderFact};
use crate::json_strict;
use crate::path_safety::{self, ReadErrorKind};
use crate::providers::{self, AuthMode};
use crate::redact;

const CHECKPOINT_MODULES: [&str; 3] = ["auto_clear", "auto_restore", "handoff_snapshot"];
const T3_RESET_MODES: [&str; 2] = ["t3_fresh_context", "codex_t3_fresh_context"];
const THREAD_TEMPLATE: &str = "{thread_key}";
const THREAD_PATH_KEYS: [&str; 2] = ["bookmark_path", "handoff_path"];

fn non_empty(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
        Some(Value::Number(n)) => n.as_f64().is_some_and(|v| v != 0.0),
    }
}

fn legacy_t3_inferred(config: &Map<String, Value>) -> bool {
    if let Some(Value::Object(ti)) = config.get("thread_identity") {
        if non_empty(ti.get("roster_path")) {
            return true;
        }
    }
    if matches!(config.get("codex_t3"), Some(v) if !v.is_null()) {
        return true;
    }
    let Some(Value::Object(modules)) = config.get("modules") else {
        return false;
    };
    if let Some(Value::Object(clear)) = modules.get("auto_clear") {
        let reset_mode = clear.get("reset_mode").and_then(Value::as_str);
        if non_empty(clear.get("t3_state_path"))
            || reset_mode.is_some_and(|m| T3_RESET_MODES.contains(&m))
            || clear.get("compact_mode").and_then(Value::as_str) == Some("t3_compact")
            || non_empty(clear.get("t3_thread_id"))
            || non_empty(clear.get("thread_token_limits"))
        {
            return true;
        }
    }
    for name in CHECKPOINT_MODULES {
        let Some(Value::Object(opts)) = modules.get(name) else {
            continue;
        };
        if non_empty(opts.get("only_thread_id")) {
            return true;
        }
        if THREAD_PATH_KEYS.iter().any(|key| {
            opts.get(*key)
                .and_then(Value::as_str)
                .is_some_and(|s| s.contains(THREAD_TEMPLATE))
        }) {
            return true;
        }
    }
    false
}

/// `Ok(true)` for T3-integrated mode, `Ok(false)` standalone, `Err(code)` for a bad shape.
pub fn t3_enabled(config: &Map<String, Value>) -> Result<bool, &'static str> {
    let integrations = match config.get("integrations") {
        None => None,
        Some(Value::Object(map)) => Some(map),
        Some(_) => return Err("integrations_not_object"),
    };
    let t3 = match integrations {
        None => None,
        Some(map) => {
            if map.keys().any(|k| k != "t3") {
                return Err("integrations_unknown_key");
            }
            match map.get("t3") {
                None => None,
                Some(Value::Object(t3)) => Some(t3),
                Some(_) => return Err("integrations_t3_not_object"),
            }
        }
    };
    if let Some(t3) = t3 {
        if t3.keys().any(|k| k != "enabled") {
            return Err("integrations_t3_unknown_key");
        }
        match t3.get("enabled") {
            None => {}
            Some(Value::Bool(b)) => return Ok(*b),
            Some(_) => return Err("integrations_t3_enabled_not_bool"),
        }
    }
    Ok(legacy_t3_inferred(config))
}

/// Light schema checks for keys the native runtime reads at startup.
pub(super) fn schema_errors(config: &Map<String, Value>) -> Vec<&'static str> {
    let mut errors = Vec::new();
    if let Err(code) = t3_enabled(config) {
        errors.push(code);
    }
    match config.get("service") {
        None | Some(Value::Null) => {}
        Some(Value::Object(svc)) => match svc.get("mode") {
            None | Some(Value::Null) => {}
            Some(Value::String(m)) if m == "auto" || m == "none" => {}
            Some(_) => errors.push("service_mode_invalid"),
        },
        Some(_) => errors.push("service_not_object"),
    }
    match config.get("interval_s") {
        None | Some(Value::Null) => {}
        Some(v) => {
            if !json_strict::finite_f64(v).is_some_and(|x| x > 0.0) {
                errors.push("interval_s_invalid");
            }
        }
    }
    match config.get("burn_mode") {
        None | Some(Value::Null) => {}
        Some(Value::Object(map)) => {
            if map.values().any(|v| !v.is_boolean()) {
                errors.push("burn_mode_not_bool");
            }
        }
        Some(_) => errors.push("burn_mode_not_object"),
    }
    errors
}

pub(super) fn skill_root(dir: &Path) -> Result<PathBuf, &'static str> {
    match path_safety::prepare_safe_path(dir, true) {
        Ok((root, true)) => Ok(root),
        Ok((_, false)) | Err(ReadErrorKind::Missing) => Err("skill_dir_missing"),
        Err(ReadErrorKind::UnsafePath) => Err("skill_dir_unsafe"),
        Err(_) => Err("skill_dir_unreadable"),
    }
}

fn env_present(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| !v.is_empty())
}

pub(super) fn check_config(
    inputs: &DoctorInputs,
    root: Option<&Path>,
    facts: &mut Facts,
) -> (Check, Option<Map<String, Value>>, Option<bool>) {
    let explicit = inputs.config_path.is_some();
    let bytes = match (&inputs.config_path, root) {
        (Some(path), _) => path_safety::read_bytes_safe(path, None, CONFIG_MAX_BYTES),
        (None, Some(root)) => {
            path_safety::read_bytes_safe(&root.join("config.json"), Some(root), CONFIG_MAX_BYTES)
        }
        (None, None) => Err(ReadErrorKind::Missing),
    };
    let bytes = match bytes {
        Ok(b) => b,
        Err(ReadErrorKind::Missing) if !explicit && root.is_some() => {
            facts.config_state = ConfigState::MissingDefaults;
            let check = Check::new("config", CheckState::Warn, "config_missing_defaults_apply").fix(
                "No config.json was found, so every setting uses its default. Copy config.example.json to config.json to change them.",
            );
            return (check, None, Some(false));
        }
        Err(ReadErrorKind::Missing) => {
            facts.config_state = ConfigState::Invalid;
            let check = Check::new("config", CheckState::Blocked, "config_missing").fix(
                "The config file you named does not exist. Pass the path of an existing config.json.",
            );
            return (check, None, None);
        }
        Err(kind) => {
            facts.config_state = ConfigState::Invalid;
            let check = Check::new(
                "config",
                CheckState::Blocked,
                format!("config_unreadable:{}", kind.as_code()),
            )
            .fix(
                "config.json could not be read safely. Make it a regular file (not a link) under 1 MiB.",
            );
            return (check, None, None);
        }
    };
    let parsed = match json_strict::parse_object_strict(&bytes) {
        Ok(map) => map,
        Err(_) => {
            facts.config_state = ConfigState::Invalid;
            let check = Check::new("config", CheckState::Blocked, "config_invalid_json").fix(
                "config.json is not a valid JSON object (duplicate keys, bad syntax or non-finite numbers). Fix it or restore it from config.example.json.",
            );
            return (check, None, None);
        }
    };
    let errors = schema_errors(&parsed);
    if !errors.is_empty() {
        facts.config_state = ConfigState::Invalid;
        let check = Check::new("config", CheckState::Blocked, "config_schema_invalid")
            .fix("config.json has values of the wrong shape. See config.example.json for each key.")
            .details(json!({ "errors": errors }));
        return (check, Some(parsed), None);
    }
    let mode = t3_enabled(&parsed).ok();
    facts.config_state = ConfigState::Valid;
    (
        Check::new("config", CheckState::Ok, "config_valid"),
        Some(parsed),
        mode,
    )
}

pub(super) fn check_providers(config: Option<&Map<String, Value>>, facts: &mut Facts) -> Check {
    let Some(config) = config else {
        let state = if facts.config_state == ConfigState::Invalid {
            CheckState::Unknown
        } else {
            CheckState::Ok
        };
        let reason = if state == CheckState::Unknown {
            "config_not_valid"
        } else {
            "no_providers_configured"
        };
        return Check::new("providers", state, reason).details(json!({ "providers": [] }));
    };
    let envelope = providers::validate_providers(&Value::Object(config.clone()), env_present);
    if !envelope.ok {
        let errors: Vec<Value> = envelope
            .errors
            .iter()
            .map(|e| {
                json!({
                    "code": redact::scrub(&e.code, None),
                    "path": redact::scrub(&e.path, None),
                })
            })
            .collect();
        facts.config_state = ConfigState::Invalid;
        return Check::new("providers", CheckState::Blocked, "provider_registry_invalid")
            .fix("Fix the providers section of config.json (see docs/PROVIDERS_SCHEMA.md). Reference API keys by environment variable name only.")
            .details(json!({ "errors": errors }));
    }
    let mut rows = Vec::new();
    let mut missing = 0usize;
    for (id, p) in &envelope.providers {
        let auth = match p.auth_mode {
            AuthMode::ApiKey if p.api_key_present => "present",
            AuthMode::ApiKey => "missing",
            AuthMode::Subscription => "subscription_login",
            AuthMode::Local => "not_required",
        };
        if p.enabled && auth == "missing" {
            missing += 1;
        }
        let env_name = p.api_key_env.as_deref().map(|n| redact::scrub(n, None));
        rows.push(json!({
            "id": redact::scrub(id, None),
            "enabled": p.enabled,
            "auth_mode": p.auth_mode.as_str(),
            "protocol": p.protocol.as_str(),
            "auth_env_var": env_name,
            "auth": auth,
        }));
        facts.providers.push(ProviderFact {
            id: redact::scrub(id, None),
            enabled: p.enabled,
            auth_mode: p.auth_mode,
            protocol: p.protocol.as_str(),
            api_key_env: env_name,
            auth,
        });
    }
    let details = json!({ "providers": rows });
    if envelope.providers.is_empty() {
        Check::new("providers", CheckState::Ok, "no_providers_configured").details(details)
    } else if missing > 0 {
        Check::new("providers", CheckState::Warn, "provider_auth_missing")
            .fix("Set the environment variable named in auth_env_var for each api_key provider, then restart the daemon. Never put the key itself in config.json.")
            .details(details)
    } else {
        Check::new("providers", CheckState::Ok, "provider_auth_present").details(details)
    }
}
