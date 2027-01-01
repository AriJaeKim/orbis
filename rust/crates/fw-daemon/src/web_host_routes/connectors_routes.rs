//! Connector metadata only. Tests inspect local configuration and never transmit credentials.
use super::{desktop_settings::*, hooks_config, *};
use fw_core::catalog_drift_state::{ConnectorEventOptIn, connector_config_fingerprint};

const MAX_CONNECTORS: usize = 32;
const MAX_CONNECTOR_EVENTS: usize = 32;
const MAX_EVENT_NAME_BYTES: usize = 64;
const MAX_LABEL_CHARS: usize = 80;
const MAX_TARGET_CHARS: usize = 120;
const MAX_ENDPOINT_BYTES: usize = 240;
const ENV_LENGTH: std::ops::RangeInclusive<usize> = 2..=128;
const PROVIDERS: &[(&str, &str)] = &[
    ("slack", "notification_sink"),
    ("discord", "notification_sink"),
    ("telegram", "notification_sink"),
    ("generic_webhook", "notification_sink"),
    ("jira", "work_tracker"),
    ("linear", "work_tracker"),
    ("github_issues", "work_tracker"),
];

pub(super) const LIST: SettingsList = SettingsList {
    key: "connectors",
    file: "connectors.json",
    max_count: MAX_CONNECTORS,
    route: DesktopRoute::Connectors,
    validate: valid,
};

fn connector_id(id: &str) -> bool {
    id.len() <= MAX_ID_BYTES
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn env_name(name: &str) -> bool {
    ENV_LENGTH.contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_uppercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

fn endpoint_url(url: &str) -> bool {
    if url.is_empty() {
        return true;
    }
    if url.len() > MAX_ENDPOINT_BYTES
        || url.contains(['?', '#', '@', '\\'])
        || url.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return false;
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    let host = rest.split('/').next().unwrap_or_default();
    match scheme {
        "https" => crate::http::parse_authority(host).is_some_and(|a| {
            crate::browser_url_policy::EgressPolicy::Endpoint.check_host_text(&a.name).is_ok()
        }),
        "http" => crate::http::is_strict_loopback_host(Some(host)),
        _ => false,
    }
}

// The credential is supplied by environment variable. Webhook tokens can also
// be path components with no recognizable API-key prefix.
pub(crate) fn safe_metadata(value: &str) -> bool {
    use fw_core::secrets::{has_url_credentials, looks_like_raw_secret};
    const MIN_OPAQUE_LEN: usize = 20;
    let sensitive = |text: &str| {
        if looks_like_raw_secret(text, false) || has_url_credentials(text) {
            return true;
        }
        let lower = text.replace('\\', "/").to_ascii_lowercase();
        if lower.contains("/services/") || lower.contains("/webhooks/") {
            return true;
        }
        lower.split('/').skip(1).any(|part| {
            part.strip_prefix("bot")
                .and_then(|s| s.split_once(':'))
                .is_some_and(|(id, token)| {
                    !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) && !token.is_empty()
                })
        }) || text.split_whitespace().any(|word| {
            let path = word.split_once("://").map_or(word, |(_, rest)| rest);
            path.split(['/', '\\']).skip(1).any(|part| {
                part.len() >= MIN_OPAQUE_LEN
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
            })
        })
    };
    if sensitive(value) {
        return false;
    }
    !value.contains('%')
        || crate::workspace_routes::percent_decode(value)
            .is_ok_and(|decoded| !decoded.contains('%') && !sensitive(&decoded))
}

fn valid_event_name(name: &str) -> bool {
    (1..=MAX_EVENT_NAME_BYTES).contains(&name.len())
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        && !name.contains("..")
        && !fw_core::secrets::looks_like_raw_secret(name, true)
        && safe_metadata(name)
}

fn valid_events(obj: &serde_json::Map<String, Value>) -> bool {
    let Some(raw) = obj.get("events") else {
        return true;
    };
    let Some(items) = raw.as_array() else {
        return false;
    };
    if items.len() > MAX_CONNECTOR_EVENTS {
        return false;
    }
    let mut seen = std::collections::HashSet::with_capacity(items.len());
    items.iter().all(|entry| {
        entry
            .as_str()
            .is_some_and(|name| valid_event_name(name) && seen.insert(name))
    })
}

fn valid_base_fields(item: &Value) -> bool {
    let Some(id) = item["id"].as_str() else {
        return false;
    };
    connector_id(id)
        && PROVIDERS.iter().any(|&(provider, kind)| {
            item["providerId"] == provider
                && item["kind"] == kind
                && (item["builtin"] == false
                    || (item["builtin"] == true && id.strip_prefix("builtin-") == Some(provider)))
        })
        && text(&item["label"], MAX_LABEL_CHARS, true)
        && item["enabled"].is_boolean()
        && item["requireHumanApproval"].is_boolean()
        && item["redactPayloads"] == true
        && item["credentialEnv"]
            .as_str()
            .is_some_and(|name| env_name(name) || (name.is_empty() && item["enabled"] == false))
        && text(&item["target"], MAX_TARGET_CHARS, false)
        && item["endpointUrl"].as_str().is_some_and(endpoint_url)
        && ["endpointUrl", "target", "label"]
            .iter()
            .all(|k| item[*k].as_str().is_some_and(safe_metadata))
}

/// Strict 11-field validator for persisted `connectors.json` (100% rollback-compatible).
fn valid(item: &Value) -> bool {
    const FIELD_COUNT: usize = 11;
    item.as_object().is_some_and(|o| o.len() == FIELD_COUNT) && valid_base_fields(item)
}

/// Request validator for `PUT /v1/connectors`, allowing optional `events`
/// opt-ins which are persisted in `catalog_drift_state.json`.
fn valid_request_item(item: &Value) -> bool {
    const REQUIRED_FIELD_COUNT: usize = 11;
    let Some(obj) = item.as_object() else {
        return false;
    };
    let expected_fields = REQUIRED_FIELD_COUNT + usize::from(obj.contains_key("events"));
    obj.len() == expected_fields && valid_base_fields(item) && valid_events(obj)
}

fn valid_request_doc(doc: &Value) -> bool {
    let Some(items) = doc[LIST.key].as_array() else {
        return false;
    };
    let mut ids = std::collections::HashSet::new();
    doc.as_object().is_some_and(|o| o.len() == 1)
        && items.len() <= MAX_CONNECTORS
        && items.iter().all(|item| {
            valid_request_item(item) && item["id"].as_str().is_some_and(|id| ids.insert(id))
        })
}

fn strip_and_extract_events(
    doc: &Value,
    omitted: &mut std::collections::BTreeMap<String, String>,
) -> Option<(Value, std::collections::BTreeMap<String, ConnectorEventOptIn>)> {
    let mut base_doc = doc.clone();
    let mut events_map = std::collections::BTreeMap::new();
    if let Some(items) = base_doc[LIST.key].as_array_mut() {
        for item in items {
            let obj = item.as_object_mut()?;
            let id = obj.get("id")?.as_str()?.to_owned();
            let raw_events = obj.remove("events");
            let config_fingerprint = connector_config_fingerprint(item)?;
            if let Some(raw_events) = raw_events {
                let arr = raw_events.as_array()?;
                if arr.is_empty() {
                    continue;
                }
                let list: Vec<String> = arr
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect();
                events_map.insert(
                    id,
                    ConnectorEventOptIn {
                        config_fingerprint,
                        events: list,
                    },
                );
            } else {
                omitted.insert(id, config_fingerprint);
            }
        }
    }
    Some((base_doc, events_map))
}

/// Opt-in list of external thread folders. The file is absent unless a person creates it.
const THREAD_CONNECTORS_FILE: &str = "thread-connectors.json";
const MAX_THREAD_CONNECTORS_BYTES: usize = 64 * 1024;

/// Scrubbed threads from the enabled folders, and whether every enabled folder was read.
/// The whole list is refused when any entry could write to its source or skip redaction.
pub(crate) fn external_threads(
    dir: &Path,
    limit: usize,
) -> io::Result<(Vec<fw_core::thread_connectors::ExternalThread>, bool)> {
    use fw_core::thread_connectors::*;
    let path = dir.join(THREAD_CONNECTORS_FILE);
    if !regular_exists_no_follow(&path)? {
        return Ok((Vec::new(), true));
    }
    let raw = crate::storage::read(&path, MAX_THREAD_CONNECTORS_BYTES)?;
    let configs: Vec<ThreadConnectorConfig> = serde_json::from_slice(&raw)?;
    if configs.len() > MAX_CONNECTORS {
        return Err(invalid("too many thread connectors"));
    }
    let builtin = default_builtin_connector_configs();
    let mut ids = std::collections::BTreeSet::new();
    for config in &configs {
        config.validate().map_err(|_| invalid("invalid thread connector"))?;
        let preset = builtin.iter().find(|preset| preset.id == config.id);
        if !config.read_only
            || !config.redact_on_ingest
            || !ids.insert(&config.id)
            || preset.is_some_and(|preset| preset.adapter != config.adapter)
        {
            return Err(invalid("invalid thread connector"));
        }
    }
    let mut registry = ThreadConnectorRegistry::new();
    let mut complete = true;
    for config in configs.into_iter().filter(|config| config.enabled) {
        // Only local folders are supported. A network path could stall every request.
        let folder = config.source_dir.as_deref().map(Path::new).is_some_and(|dir| {
            dir.is_absolute()
                && !dir.to_string_lossy().replace('\\', "/").starts_with("//")
                && std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir())
                && std::fs::read_dir(dir).is_ok()
        });
        if config.adapter != ThreadConnectorAdapter::JsonlDir || !folder {
            complete = false;
            continue;
        }
        JsonlThreadConnector::new(config)
            .and_then(|connector| registry.register(Box::new(connector)))
            .map_err(|_| invalid("invalid thread connector"))?;
    }
    let mut threads = registry.collect_enabled_threads(limit);
    for config in registry.configs() {
        // The reader stops at the limit, so a full page may have left threads out.
        complete &= threads.iter().filter(|t| t.connector_id == config.id).count() < limit;
    }
    // Other programs write these files. A thread without a real time cannot be ordered.
    threads.retain_mut(|thread| {
        let parsed = chrono::DateTime::parse_from_rfc3339(&thread.updated_at);
        if let Ok(time) = &parsed {
            thread.updated_at = time.to_utc().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        }
        complete &= parsed.is_ok();
        parsed.is_ok()
    });
    Ok((threads, complete))
}

pub(super) fn load_with_events(dir: &Path) -> io::Result<Value> {
    let path = dir.join(LIST.file);
    // An absent base has no opt-ins. Avoid creating a lock in an empty state directory.
    if !regular_exists_no_follow(&path)? {
        return Ok(json!({(LIST.key): []}));
    }
    // Match PUT's lock order and wait for commit or rollback before either read.
    let _lock = hooks_config::lock_for_edit(&path)?;
    let mut doc = LIST.load(dir)?;
    let catalog = crate::model_drift::ModelDriftStore::new(dir)
        .load_catalog_drift()
        .map_err(|_| invalid("invalid catalog drift state"))?;
    if !catalog.connector_events.is_empty()
        && let Some(items) = doc[LIST.key].as_array_mut()
    {
        for item in items {
            let actual_fingerprint = connector_config_fingerprint(item);
            let Some(obj) = item.as_object_mut() else {
                continue;
            };
            if let Some(opt_in) = obj
                .get("id")
                .and_then(Value::as_str)
                .and_then(|id| catalog.connector_events.get(id))
                && actual_fingerprint.as_deref() == Some(opt_in.config_fingerprint.as_str())
            {
                obj.insert("events".to_owned(), json!(opt_in.events));
            }
        }
    }
    Ok(doc)
}

pub(super) fn save_with_events(dir: &Path, body: &Value, now_ms: i64) -> Result<(), Response> {
    save_with_events_using(dir, body, now_ms, save_locked)
}

pub(crate) fn save_with_events_using(
    dir: &Path,
    body: &Value,
    now_ms: i64,
    save_base: impl FnOnce(&Path, &Value) -> io::Result<()>,
) -> Result<(), Response> {
    if !valid_request_doc(body) {
        return Err(bad_request());
    }
    let mut omitted = std::collections::BTreeMap::new();
    let Some((base_doc, events_map)) = strip_and_extract_events(body, &mut omitted) else {
        return Err(bad_request());
    };
    let connectors_path = dir.join(LIST.file);
    // Lock order: connectors.json.lock -> catalog_drift_state.json.lock.
    // Hold connectors.json.lock across BOTH sidecar update and connectors.json
    // commit so sidecar failures return HTTP 503 without mutating connectors.json
    // and concurrent PUT /v1/connectors calls cannot interleave stale allowlists.
    let lock = hooks_config::lock_for_edit(&connectors_path).map_err(|_| unavailable())?;
    if regular_exists_no_follow(&connectors_path).is_err() {
        return Err(unavailable());
    }
    let drift = crate::model_drift::ModelDriftStore::new(dir);
    // Observations take this same sidecar lock before selecting delivery targets.
    let guard = drift.catalog_guard().map_err(|_| unavailable())?;
    let snapshot = drift.snapshot_catalog_bytes_unlocked().map_err(|_| unavailable())?;
    let changed = drift
        .set_connector_events_unlocked(&guard, events_map, &omitted, now_ms)
        .map_err(|_| unavailable())?;
    commit_with_recovery(
        lock,
        || save_base(&connectors_path, &base_doc),
        || {
            if changed {
                drift.restore_catalog_bytes_unlocked(snapshot.as_deref())?;
            }
            Ok(())
        },
    )
}

fn commit_with_recovery(
    _lock: fw_core::storage::SidecarLock,
    commit: impl FnOnce() -> io::Result<()>,
    rollback: impl FnOnce() -> io::Result<()>,
) -> Result<(), Response> {
    if commit().is_err() {
        return match rollback() {
            Ok(()) => Err(unavailable()),
            Err(_) => Err(crate::http::error(503, "connector_events_rollback_failed")),
        };
    }
    Ok(())
}

#[test]
fn rollback_failure_is_visible_and_keeps_connector_lock() {
    use std::time::Duration;
    let dir = crate::storage::tests::TempDir::new("connector-recovery");
    let path = dir.path().join(LIST.file);
    let lock = hooks_config::lock_for_edit(&path).unwrap();
    let response = commit_with_recovery(
        lock,
        || Err(io::Error::other("base write failed")),
        || {
            let wait = Duration::from_millis(5);
            assert!(
                fw_core::storage::lock_sidecar(&path.with_extension("json.lock"), wait, wait)
                    .is_err()
            );
            Err(io::Error::other("rollback failed"))
        },
    )
    .unwrap_err();
    assert_eq!(response.status, 503);
    assert!(
        String::from_utf8(response.body)
            .unwrap()
            .contains("connector_events_rollback_failed")
    );
    let _released = hooks_config::lock_for_edit(&path).unwrap();
}

pub(super) fn test(dir: &Path, id: &str) -> Response {
    if !connector_id(id) {
        return bad_request();
    }
    let Ok(doc) = LIST.load(dir) else {
        return unavailable();
    };
    let entry = doc[LIST.key]
        .as_array()
        .and_then(|items| items.iter().find(|c| c["id"] == id));
    let builtin = PROVIDERS
        .iter()
        .any(|&(provider, _)| id.strip_prefix("builtin-") == Some(provider));
    if entry.is_none() && !builtin {
        return error(404, "connector_not_found");
    }
    // LIST.load has revalidated the endpoint and environment variable name.
    // Unconfigured built-ins have an empty credentialEnv in the desktop catalog.
    let configured = entry
        .and_then(|c| c["credentialEnv"].as_str())
        .filter(|name| !name.is_empty())
        .and_then(std::env::var_os)
        .is_some_and(|secret| !secret.is_empty());
    let detail = if configured {
        "Credential present and endpoint configuration valid."
    } else {
        "Credential unavailable or not configured."
    };
    let mut receipt =
        json!({"schema_version":SCHEMA_VERSION,"id":id,"ok":configured,"detail":detail});
    if id == "builtin-jira" || entry.is_some_and(|c| c["providerId"] == "jira") {
        receipt["adf_format"] = adf_format_check();
    }
    json_response(200, &receipt)
}

/// Checks locally that the Markdown sent to Jira survives its document format.
/// It reports on this build, so it never changes the credential result in `ok`.
fn adf_format_check() -> Value {
    use fw_core::jira_adf::{MAX_NESTING_DEPTH, adf_to_markdown, markdown_to_adf};
    const SAMPLE: &str = "# Orbis\n\n**bold** and `code`\n\n- one\n- two";
    let doc = markdown_to_adf(SAMPLE);
    let ok = doc["type"] == "doc"
        && doc["version"] == 1
        && markdown_to_adf(&adf_to_markdown(&doc)) == doc
        && adf_to_markdown(&doc).contains("**bold**");
    json!({"ok": ok, "max_nesting_depth": MAX_NESTING_DEPTH})
}

#[cfg(test)]
mod endpoint_tests {
    use super::{endpoint_url, test};
    use serde_json::{Value, json};

    #[test]
    fn jira_connector_test_verifies_adf_markdown_roundtrip() {
        let dir = crate::storage::tests::temp_root("jira-adf-check");
        std::fs::create_dir_all(&dir).unwrap();
        let check = |id: &str| {
            let response = test(&dir, id);
            assert_eq!(response.status, 200);
            serde_json::from_slice::<Value>(&response.body).unwrap()
        };
        let receipt = check("builtin-jira");
        assert_eq!(receipt["adf_format"], json!({"ok": true, "max_nesting_depth": 32}));
        // The format check is not evidence of a working credential.
        assert_eq!(receipt["ok"], false);
        assert!(check("builtin-slack").get("adf_format").is_none());
    }

    #[test]
    fn endpoints_follow_the_shared_egress_policy() {
        for host in [
            "169.254.169.254",
            "2852039166",
            "metadata.google.internal",
            "[fd20:ce::254]",
            "[::ffff:169.254.169.254]",
            "0.0.0.0",
            "hooks.example.com:0443",
            "metadata.google.internal..",
            "localhost..",
            "...",
        ] {
            assert!(!endpoint_url(&format!("https://{host}/hook")), "{host}");
        }
        for host in ["hooks.example.com", "192.168.1.10:8443", "box.tail1234.ts.net"] {
            assert!(endpoint_url(&format!("https://{host}/hook")), "{host}");
        }
    }
}
