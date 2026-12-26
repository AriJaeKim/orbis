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
    pub(super) fn set_enabled(
        &mut self,
        name: &str,
        enabled: bool,
    ) -> Result<Option<bool>, ConfigError> {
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
                let was_enabled = server
                    .get("enabled")
                    .and_then(Item::as_bool)
                    .unwrap_or(true);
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
