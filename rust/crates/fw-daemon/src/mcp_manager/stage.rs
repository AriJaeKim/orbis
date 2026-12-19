//! Project only enabled user-configured MCP servers into a staged private CLI home.
//!
//! Never copies auth tokens, sessions, or unrelated provider settings; disabled
//! MCP servers are excluded so staged agent runs only load enabled servers.

use super::{
    Target,
    config::{Config, read_config},
};
use crate::storage;
use serde_json::{Map, Value, json};
use std::{io, path::Path};
use toml_edit::{DocumentMut, Item, Table};

fn enabled_json_servers(home: &Path, target: Target) -> Option<Map<String, Value>> {
    let original = read_config(&target.path(home)).ok()??;
    let Config::Json(root) = Config::parse(target, Some(&original.bytes)).ok()? else {
        return None;
    };
    let servers = root.get("mcpServers")?.as_object()?;
    let mut enabled = Map::new();
    for (name, entry) in servers {
        let Some(server) = entry.as_object() else {
            continue;
        };
        if server
            .get("disabled")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            continue;
        }
        enabled.insert(name.clone(), Value::Object(server.clone()));
    }
    (!enabled.is_empty()).then_some(enabled)
}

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
        if !server.get("enabled").and_then(Item::as_bool).unwrap_or(true) {
            continue;
        }
        out_servers.insert(name, entry.clone());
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
/// Writes nothing when the user has no enabled MCP servers configured for `provider`.
pub(crate) fn stage_enabled_for_provider(
    user_home: &Path,
    provider: &str,
    staged_root: &Path,
) -> io::Result<()> {
    match provider {
        "gemini" => {
            if let Some(servers) = enabled_json_servers(user_home, Target::Antigravity) {
                write_json_servers(
                    &staged_root.join(".gemini/config/mcp_config.json"),
                    servers,
                )?;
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
