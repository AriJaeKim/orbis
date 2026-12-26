fn enabled_codex_toml(home: &Path) -> Option<Vec<u8>> {
    let original = read_config(&Target::Codex.path(home)).ok()??;
    let Config::Toml(doc) = Config::parse(Target::Codex, Some(&original.bytes)).ok()? else {
        return None;
    };
    let servers = doc.get("mcp_servers")?.as_table_like()?;
    let mut out_servers = Table::new();
    for (name, entry) in servers.iter() {
        let Some(server) = entry.as_table_like() else {
            continue;
        };
        if !server
            .get("enabled")
            .and_then(Item::as_bool)
            .unwrap_or(true)
        {
            continue;
        }
        let mut cloned = entry.clone();
        if !unpin_codex_server(name, &mut cloned) {
            continue;
        }
        out_servers.insert(name, cloned);
    }
    if out_servers.is_empty() {
        return None;
    }
    let mut out = DocumentMut::new();
    out.insert("mcp_servers", Item::Table(out_servers));
    let mut bytes = out.to_string().into_bytes();
    if !bytes.ends_with(b"\n") {
        bytes.push(b'\n');
    }
    Some(bytes)
}

fn write_json_servers(dest: &Path, servers: Map<String, Value>) -> io::Result<()> {
    if let Some(parent) = dest.parent() {
        storage::ensure_dir_no_reparse(parent)?;
    }
    let mut bytes =
        serde_json::to_vec_pretty(&json!({"mcpServers": servers})).map_err(io::Error::other)?;
    bytes.push(b'\n');
    storage::atomic_private_local(dest, &bytes)
}

/// Stage enabled MCP server definitions from `user_home` into a fresh `PrivateHome` root.
///
/// Limits saved on an `fw-mcp` entry are removed, because Orbis sets them for each launch.
/// Writes nothing when the user has no enabled MCP servers configured for `provider`.
pub(crate) fn stage_enabled_for_provider(
    user_home: &Path,
    provider: &str,
    staged_root: &Path,
) -> io::Result<()> {
    match provider {
        "gemini" => {
            if let Some(servers) = enabled_json_servers(user_home, Target::Antigravity) {
                write_json_servers(&staged_root.join(".gemini/config/mcp_config.json"), servers)?;
            }
        }
        "codex" => {
            if let Some(bytes) = enabled_codex_toml(user_home) {
                storage::atomic_private_local(&staged_root.join("config.toml"), &bytes)?;
            }
        }
        "claude" => {
            if let Some(servers) = enabled_json_servers(user_home, Target::Claude) {
                write_json_servers(&staged_root.join(".claude.json"), servers)?;
            }
            if let Some(servers) = enabled_json_servers(user_home, Target::ClaudeSettings) {
                write_json_servers(&staged_root.join("settings.json"), servers)?;
            }
        }
        _ => {}
    }
    Ok(())
}
