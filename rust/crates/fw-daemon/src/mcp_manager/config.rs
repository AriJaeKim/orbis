//! Config parsing, redacted inventory, atomic edits, and rollback for CLI MCP configs.

use super::{
    MAX_CONFIG_BYTES, REDACTED_VALUE, Target, Transport, Upsert, redact_map,
    stage::{
        forward_permission_env_vars, is_codex_fw_mcp_stdio, is_permission_env_key,
    },
    summary,
};
use crate::{
    http::{Response, SCHEMA_VERSION, error},
    storage,
};
use fw_core::json::{Limits, parse_strict};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeMap,
    fs::Permissions,
    io,
    path::{Path, PathBuf},
};
use toml_edit::{Array, DocumentMut, InlineTable, Item, Table, TableLike, value};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ConfigError {
    InvalidConfig,
    InvalidRequest,
    NotFound,
    Io,
    Conflict,
    RollbackFailed,
}

impl From<io::Error> for ConfigError {
    fn from(_: io::Error) -> Self {
        Self::Io
    }
}

impl ConfigError {
    pub(super) fn code(&self) -> &'static str {
        match self {
            Self::InvalidConfig => "invalid_provider_config",
            Self::InvalidRequest => "invalid_mcp_server",
            Self::NotFound => "mcp_server_not_found",
            Self::Io => "provider_config_unavailable",
            Self::Conflict => "provider_config_changed",
            Self::RollbackFailed => "provider_config_rollback_failed",
        }
    }

    pub(super) fn response(self) -> Response {
        let status = match self {
            Self::InvalidRequest => 400,
            Self::NotFound => 404,
            Self::Conflict => 409,
            Self::InvalidConfig | Self::Io | Self::RollbackFailed => 503,
        };
        error(status, self.code())
    }
}

pub(super) struct Original {
    pub(super) bytes: Vec<u8>,
    pub(super) permissions: Permissions,
}

pub(super) fn read_config(path: &Path) -> Result<Option<Original>, ConfigError> {
    storage::verify_parent_no_reparse(path)?;
    if !storage::regular_exists_no_follow(path)? {
        return Ok(None);
    }
    let (bytes, permissions) = storage::read_with_permissions(path, MAX_CONFIG_BYTES)?;
    Ok(Some(Original { bytes, permissions }))
}

pub(super) enum Config {
    Json(Map<String, Value>),
    Toml(DocumentMut),
}

fn json_transport(server: &Map<String, Value>) -> &'static str {
    match server.get("type").and_then(Value::as_str) {
        Some("http") => "http",
        Some("sse") => "sse",
        Some("stdio") => "stdio",
        _ if server.contains_key("command") => "stdio",
        _ => "remote",
    }
}

fn toml_transport(server: &dyn TableLike) -> &'static str {
    match server.get("transport").and_then(Item::as_str) {
        Some("http") => "http",
        Some("sse") => "sse",
        Some("stdio") => "stdio",
        _ if server.get("command").is_some() => "stdio",
        _ => "remote",
    }
}

fn json_matches_destination(
    target: Target,
    input: &Upsert,
    existing: &Map<String, Value>,
) -> bool {
    if json_transport(existing) != input.transport.as_str() {
        return false;
    }
    match input.transport {
        Transport::Stdio => {
            let cmd_matches = existing.get("command").and_then(Value::as_str)
                == input.command.as_deref();
            let args_matches = match existing.get("args") {
                None => input.args.is_empty(),
                Some(Value::Array(arr)) => {
                    arr.len() == input.args.len()
                        && arr
                            .iter()
                            .zip(&input.args)
                            .all(|(a, b)| a.as_str() == Some(b.as_str()))
                }
                Some(_) => false,
            };
            cmd_matches && args_matches
        }
        Transport::Http | Transport::Sse => {
            let url_key = if target == Target::Antigravity {
                "serverUrl"
            } else {
                "url"
            };
            existing.get(url_key).and_then(Value::as_str) == input.url.as_deref()
        }
    }
}

fn toml_matches_destination(input: &Upsert, existing: &dyn TableLike) -> bool {
    if toml_transport(existing) != input.transport.as_str() {
        return false;
    }
    match input.transport {
        Transport::Stdio => {
            let cmd_matches =
                existing.get("command").and_then(Item::as_str) == input.command.as_deref();
            let args_matches = match existing.get("args") {
                None => input.args.is_empty(),
                Some(item) => item.as_array().is_some_and(|arr| {
                    arr.len() == input.args.len()
                        && arr
                            .iter()
                            .zip(&input.args)
                            .all(|(a, b)| a.as_str() == Some(b.as_str()))
                }),
            };
            cmd_matches && args_matches
        }
        Transport::Http | Transport::Sse => {
            existing.get("url").and_then(Item::as_str) == input.url.as_deref()
        }
    }
}

fn resolve_redacted_json(
    incoming: &BTreeMap<String, String>,
    existing: Option<&Map<String, Value>>,
    field: &str,
    allow_preserve: bool,
) -> Result<BTreeMap<String, String>, ConfigError> {
    let prior = allow_preserve
        .then(|| existing.and_then(|s| s.get(field)).and_then(Value::as_object))
        .flatten();
    let mut resolved = BTreeMap::new();
    for (key, val) in incoming {
        if val == REDACTED_VALUE {
            let Some(saved) = prior.and_then(|m| m.get(key)).and_then(Value::as_str) else {
                return Err(ConfigError::InvalidRequest);
            };
            resolved.insert(key.clone(), saved.to_owned());
        } else {
            resolved.insert(key.clone(), val.clone());
        }
    }
    Ok(resolved)
}

fn resolve_redacted_toml(
    incoming: &BTreeMap<String, String>,
    existing: Option<&dyn TableLike>,
    fields: &[&str],
    allow_preserve: bool,
) -> Result<BTreeMap<String, String>, ConfigError> {
    let prior = allow_preserve
        .then(|| {
            existing.and_then(|s| {
                fields
                    .iter()
                    .find_map(|f| s.get(f).and_then(Item::as_table_like))
            })
        })
        .flatten();
    let mut resolved = BTreeMap::new();
    for (key, val) in incoming {
        if val == REDACTED_VALUE {
            let Some(saved) = prior.and_then(|m| m.get(key)).and_then(Item::as_str) else {
                return Err(ConfigError::InvalidRequest);
            };
            resolved.insert(key.clone(), saved.to_owned());
        } else {
            resolved.insert(key.clone(), val.clone());
        }
    }
    Ok(resolved)
}

/// The requested env without the permission variables when the entry starts `fw-mcp`. Orbis
/// sets those for each launch, and a saved value would replace that launch's limit.
fn requested_env(name: &str, input: &Upsert) -> BTreeMap<String, String> {
    let args: Vec<&str> = input.args.iter().map(String::as_str).collect();
    let mut env = input.env.clone();
    if input.transport == Transport::Stdio
        && is_codex_fw_mcp_stdio(name, input.command.as_deref(), &args)
    {
        env.retain(|key, _| !is_permission_env_key(key));
    }
    env
}

fn build_json_entry(
    target: Target,
    name: &str,
    input: &Upsert,
    existing: Option<&Map<String, Value>>,
) -> Result<Value, ConfigError> {
    let allow_preserve = existing.is_some_and(|ex| json_matches_destination(target, input, ex));
    let env =
        resolve_redacted_json(&requested_env(name, input), existing, "env", allow_preserve)?;
    let mut obj = Map::new();
    match input.transport {
        Transport::Stdio => {
            obj.insert(
                "command".into(),
                Value::String(input.command.clone().unwrap_or_default()),
            );
            obj.insert("args".into(), json!(input.args));
            obj.insert("env".into(), json!(env));
        }
        Transport::Http | Transport::Sse => {
            let headers =
                resolve_redacted_json(&input.headers, existing, "headers", allow_preserve)?;
            obj.insert("type".into(), Value::String(input.transport.as_str().into()));
            let url_key = if target == Target::Antigravity {
                "serverUrl"
            } else {
                "url"
            };
            obj.insert(
                url_key.into(),
                Value::String(input.url.clone().unwrap_or_default()),
            );
            if !headers.is_empty() {
                obj.insert("headers".into(), json!(headers));
            }
            if !env.is_empty() {
                obj.insert("env".into(), json!(env));
            }
        }
    }
    if !input.enabled {
        obj.insert("disabled".into(), Value::Bool(true));
    }
    Ok(Value::Object(obj))
}

fn build_toml_entry(
    name: &str,
    input: &Upsert,
    existing: Option<&dyn TableLike>,
) -> Result<InlineTable, ConfigError> {
    let allow_preserve = existing.is_some_and(|ex| toml_matches_destination(input, ex));
    let env =
        resolve_redacted_toml(&requested_env(name, input), existing, &["env"], allow_preserve)?;
    let mut server = InlineTable::new();
    match input.transport {
        Transport::Stdio => {
            let args: Array = input.args.iter().map(String::as_str).collect();
            let env_tbl: InlineTable = env
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            server.insert("command", input.command.as_deref().unwrap_or_default().into());
            server.insert("args", args.into());
            server.insert("env", env_tbl.into());
            let prior_env_vars = existing
                .filter(|_| allow_preserve)
                .and_then(|ex| ex.get("env_vars"))
                .and_then(Item::as_array);
            let arg_refs: Vec<&str> = input.args.iter().map(String::as_str).collect();
            let env_vars = if is_codex_fw_mcp_stdio(name, input.command.as_deref(), &arg_refs) {
                forward_permission_env_vars(prior_env_vars)
            } else {
                prior_env_vars.cloned().unwrap_or_default()
            };
            if !env_vars.is_empty() {
                server.insert("env_vars", env_vars.into());
            }
        }
        Transport::Http | Transport::Sse => {
            let headers = resolve_redacted_toml(
                &input.headers,
                existing,
                &["http_headers", "headers"],
                allow_preserve,
            )?;
            server.insert("url", input.url.as_deref().unwrap_or_default().into());
            server.insert("transport", input.transport.as_str().into());
            if !headers.is_empty() {
                let hdr_tbl: InlineTable = headers
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.as_str()))
                    .collect();
                server.insert("http_headers", hdr_tbl.into());
            }
            if !env.is_empty() {
                let env_tbl: InlineTable = env
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.as_str()))
                    .collect();
                server.insert("env", env_tbl.into());
            }
        }
    }
    if !input.enabled {
        server.insert("enabled", false.into());
    }
    Ok(server)
}

impl Config {
    pub(super) fn parse(target: Target, bytes: Option<&[u8]>) -> Result<Self, ConfigError> {
        if bytes.is_some_and(|bytes| bytes.starts_with(b"\xef\xbb\xbf")) {
            return Err(ConfigError::InvalidConfig);
        }
        if target == Target::Codex {
            let text = std::str::from_utf8(bytes.unwrap_or_default())
                .map_err(|_| ConfigError::InvalidConfig)?;
            return text
                .parse()
                .map(Self::Toml)
                .map_err(|_| ConfigError::InvalidConfig);
        }
        match parse_strict(bytes.unwrap_or(b"{}"), Limits::default()) {
            Ok(Value::Object(root)) => Ok(Self::Json(root)),
            _ => Err(ConfigError::InvalidConfig),
        }
    }

    pub(super) fn list(&self, target: Target) -> Result<Vec<Value>, ConfigError> {
        let mut result = Vec::new();
        match self {
            Self::Json(root) => {
                if let Some(servers) = root.get("mcpServers") {
                    for (name, entry) in servers.as_object().ok_or(ConfigError::InvalidConfig)? {
                        let server = entry.as_object().ok_or(ConfigError::InvalidConfig)?;
                        let env = redact_map(
                            server
                                .get("env")
                                .and_then(Value::as_object)
                                .into_iter()
                                .flat_map(|table| table.keys().map(String::as_str)),
                        );
                        let headers = redact_map(
                            server
                                .get("headers")
                                .and_then(Value::as_object)
                                .into_iter()
                                .flat_map(|table| table.keys().map(String::as_str)),
                        );
                        let enabled = !server
                            .get("disabled")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        result.push(summary(
                            target,
                            name,
                            json_transport(server),
                            enabled,
                            env,
                            headers,
                        ));
                    }
                }
            }
            Self::Toml(doc) => {
                if let Some(servers) = doc.get("mcp_servers") {
                    for (name, entry) in servers
                        .as_table_like()
                        .ok_or(ConfigError::InvalidConfig)?
                        .iter()
                    {
                        let server = entry.as_table_like().ok_or(ConfigError::InvalidConfig)?;
                        let env = redact_map(
                            server
                                .get("env")
                                .and_then(Item::as_table_like)
                                .into_iter()
                                .flat_map(|table| table.iter().map(|(key, _)| key)),
                        );
                        let headers = redact_map(
                            server
                                .get("http_headers")
                                .or_else(|| server.get("headers"))
                                .and_then(Item::as_table_like)
                                .into_iter()
                                .flat_map(|table| table.iter().map(|(key, _)| key)),
                        );
                        let enabled = server
                            .get("enabled")
                            .and_then(Item::as_bool)
                            .unwrap_or(true);
                        result.push(summary(
                            target,
                            name,
                            toml_transport(server),
                            enabled,
                            env,
                            headers,
                        ));
                    }
                }
            }
        }
        Ok(result)
    }

    pub(super) fn edit(
        &mut self,
        target: Target,
        name: &str,
        upsert: Option<&Upsert>,
    ) -> Result<bool, ConfigError> {
        match self {
            Self::Json(root) => {
                if upsert.is_none() && !root.contains_key("mcpServers") {
                    return Ok(false);
                }
                let servers = root
                    .entry("mcpServers")
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .ok_or(ConfigError::InvalidConfig)?;
                if let Some(input) = upsert {
                    let existing = servers.get(name).and_then(Value::as_object);
                    let entry = build_json_entry(target, name, input, existing)?;
                    if servers.get(name) == Some(&entry) {
                        return Ok(false);
                    }
                    servers.insert(name.to_owned(), entry);
                    Ok(true)
                } else {
                    Ok(servers.remove(name).is_some())
                }
            }
            Self::Toml(doc) => {
                if upsert.is_none() && doc.get("mcp_servers").is_none() {
                    return Ok(false);
                }
                let servers = doc
                    .as_table_mut()
                    .entry("mcp_servers")
                    .or_insert_with(|| Item::Table(Table::new()))
                    .as_table_like_mut()
                    .ok_or(ConfigError::InvalidConfig)?;
                if let Some(input) = upsert {
                    let existing = servers.get(name).and_then(Item::as_table_like);
                    let server = build_toml_entry(name, input, existing)?;
                    servers.insert(name, value(server));
                    Ok(true)
                } else {
                    Ok(servers.remove(name).is_some())
                }
            }
        }
    }

    /// Returns `Ok(None)` when `name` is absent from this config, `Ok(Some(changed))` when found.
    pub(super) fn set_enabled(&mut self, name: &str, enabled: bool) -> Result<Option<bool>, ConfigError> {
        match self {
            Self::Json(root) => {
                let Some(servers) = root.get_mut("mcpServers") else {
                    return Ok(None);
                };
                let servers = servers.as_object_mut().ok_or(ConfigError::InvalidConfig)?;
                let Some(entry) = servers.get_mut(name) else {
                    return Ok(None);
                };
                let server = entry.as_object_mut().ok_or(ConfigError::InvalidConfig)?;
                let was_enabled = !server
                    .get("disabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if was_enabled == enabled {
                    return Ok(Some(false));
                }
                if enabled {
                    server.remove("disabled");
                } else {
                    server.insert("disabled".into(), Value::Bool(true));
                }
                Ok(Some(true))
            }
            Self::Toml(doc) => {
                let Some(servers) = doc.get_mut("mcp_servers") else {
                    return Ok(None);
                };
                let servers = servers
                    .as_table_like_mut()
                    .ok_or(ConfigError::InvalidConfig)?;
                let Some(entry) = servers.get_mut(name) else {
                    return Ok(None);
                };
                let server = entry
                    .as_table_like_mut()
                    .ok_or(ConfigError::InvalidConfig)?;
                let was_enabled = server.get("enabled").and_then(Item::as_bool).unwrap_or(true);
                if was_enabled == enabled {
                    return Ok(Some(false));
                }
                if enabled {
                    server.remove("enabled");
                } else {
                    server.insert("enabled", value(false));
                }
                Ok(Some(true))
            }
        }
    }

    pub(super) fn encode(&self) -> Result<Vec<u8>, ConfigError> {
        let mut bytes = match self {
            Self::Json(root) => {
                serde_json::to_vec_pretty(root).map_err(|_| ConfigError::InvalidConfig)?
            }
            Self::Toml(doc) => doc.to_string().into_bytes(),
        };
        if !bytes.ends_with(b"\n") {
            bytes.push(b'\n');
        }
        if bytes.len() > MAX_CONFIG_BYTES {
            return Err(ConfigError::InvalidConfig);
        }
        Ok(bytes)
    }
}

pub(super) struct Change {
    pub(super) target: Target,
    pub(super) path: PathBuf,
    pub(super) before: Option<Original>,
    pub(super) after: Vec<u8>,
}

impl Change {
    fn backup(&self) -> Result<(), ConfigError> {
        let parent = self.path.parent().ok_or(ConfigError::Io)?;
        storage::ensure_dir_no_reparse(parent)?;
        if let Some(original) = &self.before {
            let mut filename = self.path.file_name().ok_or(ConfigError::Io)?.to_os_string();
            filename.push(".orbis.bak");
            let backup = parent.join(filename);
            storage::regular_exists_no_follow(&backup)?;
            storage::atomic(&backup, &original.bytes, None)?;
        }
        Ok(())
    }

    fn apply(&self) -> Result<(), ConfigError> {
        let current = read_config(&self.path)?;
        if current.as_ref().map(|file| &file.bytes) != self.before.as_ref().map(|file| &file.bytes)
        {
            return Err(ConfigError::Conflict);
        }
        let perms = current.map(|file| file.permissions);
        storage::atomic(&self.path, &self.after, perms)?;
        Ok(())
    }

    fn rollback(&self) -> Result<(), ConfigError> {
        let current = read_config(&self.path)?;
        if current.as_ref().map(|file| &file.bytes) != Some(&self.after) {
            return Err(ConfigError::Conflict);
        }
        if let Some(original) = &self.before {
            storage::atomic(
                &self.path,
                &original.bytes,
                Some(original.permissions.clone()),
            )?;
        } else {
            storage::remove_if_present(&self.path)?;
            #[cfg(unix)]
            storage::sync_dir(self.path.parent().ok_or(ConfigError::Io)?)?;
        }
        Ok(())
    }
}

pub(super) fn update(
    home: &Path,
    targets: &[Target],
    name: &str,
    upsert: Option<&Upsert>,
) -> Result<Value, ConfigError> {
    let mut changes = Vec::new();
    for &target in targets {
        let path = target.path(home);
        let before = read_config(&path)?;
        let mut config = Config::parse(target, before.as_ref().map(|file| file.bytes.as_slice()))?;
        if config.edit(target, name, upsert)? {
            let after = config.encode()?;
            if before.as_ref().is_some_and(|file| file.bytes == after) {
                continue;
            }
            changes.push(Change {
                target,
                path,
                before,
                after,
            });
        }
    }
    commit_changes(&changes)?;
    let changed: Vec<_> = changes.iter().map(|change| change.target.id()).collect();
    Ok(json!({"schema_version": SCHEMA_VERSION, "ok": true, "name": name, "changed": changed}))
}

pub(super) fn patch_enabled(
    home: &Path,
    targets: &[Target],
    name: &str,
    enabled: bool,
) -> Result<Value, ConfigError> {
    let mut changes = Vec::new();
    let mut found = false;
    for &target in targets {
        let path = target.path(home);
        let before = read_config(&path)?;
        if before.is_none() {
            continue;
        }
        let mut config = Config::parse(target, before.as_ref().map(|file| file.bytes.as_slice()))?;
        if let Some(changed) = config.set_enabled(name, enabled)? {
            found = true;
            if changed {
                let after = config.encode()?;
                if !before.as_ref().is_some_and(|file| file.bytes == after) {
                    changes.push(Change {
                        target,
                        path,
                        before,
                        after,
                    });
                }
            }
        }
    }
    if !found {
        return Err(ConfigError::NotFound);
    }
    commit_changes(&changes)?;
    let changed: Vec<_> = changes.iter().map(|change| change.target.id()).collect();
    Ok(json!({
        "schema_version": SCHEMA_VERSION,
        "ok": true,
        "name": name,
        "enabled": enabled,
        "changed": changed
    }))
}

fn commit_changes(changes: &[Change]) -> Result<(), ConfigError> {
    for change in changes {
        change.backup()?;
    }
    apply_changes(changes)
}

pub(super) fn apply_changes(changes: &[Change]) -> Result<(), ConfigError> {
    for (index, change) in changes.iter().enumerate() {
        if let Err(err) = change.apply() {
            let mut rollback_failed = false;
            if err == ConfigError::Io {
                match read_config(&change.path) {
                    Ok(file) if file.as_ref().map(|file| &file.bytes) == Some(&change.after) => {
                        rollback_failed = change.rollback().is_err();
                    }
                    Ok(file) => {
                        rollback_failed = file.as_ref().map(|file| &file.bytes)
                            != change.before.as_ref().map(|file| &file.bytes);
                    }
                    Err(_) => rollback_failed = true,
                }
            }
            for applied in changes[..index].iter().rev() {
                rollback_failed |= applied.rollback().is_err();
            }
            return Err(if rollback_failed {
                ConfigError::RollbackFailed
            } else {
                err
            });
        }
    }
    Ok(())
}
