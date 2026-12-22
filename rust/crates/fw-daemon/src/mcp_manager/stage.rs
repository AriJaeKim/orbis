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
use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
};
use toml_edit::{Array, DocumentMut, Item, Table, TableLike, value};

/// Environment variables Codex must forward to stdio `fw-mcp` / Orbis MCP servers.
pub(super) const CODEX_FW_MCP_ENV_VARS: [&str; 2] = [
    "FW_PERMISSION_MODE",
    fw_contract::tool_profile::TOOL_PROFILE_ENV,
];

pub(super) fn is_codex_fw_mcp_stdio(name: &str, command: Option<&str>, args: &[&str]) -> bool {
    let Some(command) = command.map(str::trim).filter(|c| !c.is_empty()) else {
        return false;
    };
    let file = Path::new(command)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(command);
    let lower = file.to_ascii_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    if stem == "fw-mcp" {
        return true;
    }
    if stem == "fleet-watch"
        && args
            .first()
            .is_some_and(|arg| arg.eq_ignore_ascii_case("mcp"))
    {
        return true;
    }
    matches!(
        name.to_ascii_lowercase().as_str(),
        "orbis" | "fleet-watch" | "fleet_watch" | "fw-mcp" | "fw_mcp"
    )
}

pub(super) fn read_toml_string_array(table: &dyn TableLike, key: &str) -> Vec<String> {
    table
        .get(key)
        .and_then(Item::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn merge_codex_env_vars(existing: Vec<String>, required: &[&str]) -> Vec<String> {
    let mut merged = existing;
    for &var in required {
        if !merged.iter().any(|item| item == var) {
            merged.push(var.to_owned());
        }
    }
    merged
}

fn table_is_codex_fw_mcp_stdio(name: &str, server: &dyn TableLike) -> bool {
    let command = server.get("command").and_then(Item::as_str);
    let args = read_toml_string_array(server, "args");
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    is_codex_fw_mcp_stdio(name, command, &arg_refs)
}

fn ensure_codex_table_env_vars(name: &str, entry: &mut Item) {
    let Some(server) = entry.as_table_like_mut() else {
        return;
    };
    if !table_is_codex_fw_mcp_stdio(name, server) {
        return;
    }
    let merged = merge_codex_env_vars(
        read_toml_string_array(server, "env_vars"),
        &CODEX_FW_MCP_ENV_VARS,
    );
    let arr: Array = merged.iter().map(String::as_str).collect();
    server.insert("env_vars", value(arr));
}

fn is_codex_override_safe_server_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// Emit Codex `-c mcp_servers.<name>.env_vars=[...]` overrides for every enabled stdio
/// `fw-mcp` / Orbis MCP server in `config_path` that does not already forward both vars.
pub(crate) fn codex_fw_mcp_env_var_args(config_path: &Path) -> Vec<String> {
    let Ok(Some(original)) = read_config(config_path) else {
        return Vec::new();
    };
    let Ok(Config::Toml(doc)) = Config::parse(Target::Codex, Some(&original.bytes)) else {
        return Vec::new();
    };
    let Some(servers) = doc.get("mcp_servers").and_then(Item::as_table_like) else {
        return Vec::new();
    };
    let mut entries: Vec<(&str, &dyn TableLike)> = servers
        .iter()
        .filter_map(|(name, entry)| Some((name, entry.as_table_like()?)))
        .collect();
    entries.sort_by_key(|(name, _)| *name);

    let mut out = Vec::new();
    for (name, server) in entries {
        if !server.get("enabled").and_then(Item::as_bool).unwrap_or(true)
            || !is_codex_override_safe_server_name(name)
            || !table_is_codex_fw_mcp_stdio(name, server)
        {
            continue;
        }
        let existing = read_toml_string_array(server, "env_vars");
        if CODEX_FW_MCP_ENV_VARS
            .iter()
            .all(|req| existing.iter().any(|v| v == req))
        {
            continue;
        }
        let merged = merge_codex_env_vars(existing, &CODEX_FW_MCP_ENV_VARS);
        let Ok(rendered) = serde_json::to_string(&merged) else {
            continue;
        };
        out.push("-c".to_owned());
        out.push(format!("mcp_servers.{name}.env_vars={rendered}"));
    }
    out
}

pub(crate) fn codex_fw_mcp_env_var_args_from_env(
    lookup: impl Fn(&str) -> Option<OsString>,
) -> Vec<String> {
    let config_path = if let Some(codex_home) = lookup("CODEX_HOME").filter(|v| !v.is_empty()) {
        PathBuf::from(codex_home).join("config.toml")
    } else {
        let Some(home) = lookup("HOME")
            .filter(|v| !v.is_empty())
            .or_else(|| lookup("USERPROFILE").filter(|v| !v.is_empty()))
            .map(PathBuf::from)
            .or_else(std::env::home_dir)
        else {
            return Vec::new();
        };
        Target::Codex.path(&home)
    };
    codex_fw_mcp_env_var_args(&config_path)
}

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
        let mut cloned = entry.clone();
        ensure_codex_table_env_vars(name, &mut cloned);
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
