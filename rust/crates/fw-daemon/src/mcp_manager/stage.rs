//! Project only enabled user-configured MCP servers into a staged private CLI home.
//!
//! Never copies auth tokens, sessions, or unrelated provider settings; disabled
//! MCP servers are excluded so staged agent runs only load enabled servers.

use super::{
    Target,
    config::{Config, read_config},
};
use crate::{runner::PermissionMode, storage, t3_provider::Auth};
use fw_core::json::{Limits, parse_strict, strip_jsonc_comments};
use serde_json::{Map, Value, json};
use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
};
use toml_edit::{Array, DocumentMut, Item, Table, TableLike, Value as TomlValue, value};

/// Environment variables Codex must forward to stdio `fw-mcp` / Orbis MCP servers.
pub(super) const CODEX_FW_MCP_ENV_VARS: [&str; 2] = [
    "FW_PERMISSION_MODE",
    fw_contract::tool_profile::TOOL_PROFILE_ENV,
];

const TOOL_PROFILE_FLAG: &str = "--tool-profile";

/// Lowercase file name of a command, without a Windows executable or script suffix.
/// Splits on both separators, so a Windows path is read the same on every host.
fn program_stem(command: &str) -> String {
    let file = command.trim().rsplit(['/', '\\']).next().unwrap_or_default();
    let lower = file.to_ascii_lowercase();
    [".exe", ".cmd", ".bat"]
        .iter()
        .find_map(|suffix| lower.strip_suffix(suffix))
        .unwrap_or(&lower)
        .to_owned()
}

/// Whether a stdio MCP server entry starts `fw-mcp`: directly, as `fleet-watch ... mcp`,
/// through a wrapper such as `cmd /c` or `sh -c`, or under a name Orbis uses for it.
pub(super) fn is_codex_fw_mcp_stdio(name: &str, command: Option<&str>, args: &[&str]) -> bool {
    let Some(command) = command.map(str::trim).filter(|c| !c.is_empty()) else {
        return false;
    };
    if matches!(
        name.to_ascii_lowercase().as_str(),
        "orbis" | "fleet-watch" | "fleet_watch" | "fw-mcp" | "fw_mcp" | "fw" | "cuw"
    ) || program_stem(command) == "fw-mcp"
        || args.iter().any(|arg| arg.to_ascii_lowercase().contains("fw-mcp"))
    {
        return true;
    }
    // A wrapper can pass the whole command line as one argument, or as the command itself.
    let words = || {
        std::iter::once(&command).chain(args).flat_map(|text| {
            std::iter::once(*text).chain(
                text.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ';' | '&' | '|')),
            )
        })
    };
    words().any(|word| program_stem(word) == "fw-mcp")
        || (words().any(|word| program_stem(word) == "fleet-watch")
            && words().any(|word| word.eq_ignore_ascii_case("mcp")))
}

/// A setting in a server's own command line that would replace the limits Orbis passes in the
/// environment, such as `--tool-profile implementation` or `env FW_PERMISSION_MODE=... fw-mcp`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StaticOverride {
    PermissionEnv,
    ToolProfile,
}

pub(super) fn command_line_override(command: Option<&str>, args: &[&str]) -> Option<StaticOverride> {
    let mentions = |needle: &str| {
        command
            .iter()
            .chain(args)
            .any(|text| text.to_ascii_lowercase().contains(&needle.to_ascii_lowercase()))
    };
    if CODEX_FW_MCP_ENV_VARS.iter().any(|key| mentions(key)) {
        Some(StaticOverride::PermissionEnv)
    } else {
        mentions(TOOL_PROFILE_FLAG).then_some(StaticOverride::ToolProfile)
    }
}

/// Which arguments to keep after dropping every `--tool-profile` flag and its value.
fn keep_without_tool_profile<'a>(args: impl Iterator<Item = Option<&'a str>>) -> Vec<bool> {
    let mut is_value = false;
    args.map(|arg| {
        if std::mem::take(&mut is_value) {
            return false;
        }
        is_value = arg == Some(TOOL_PROFILE_FLAG);
        !is_value
            && !arg.is_some_and(|arg| {
                arg.strip_prefix(TOOL_PROFILE_FLAG).is_some_and(|rest| rest.starts_with('='))
            })
    })
    .collect()
}

#[cfg(test)]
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

/// A server's `env_vars` with both permission variables added as plain names.
///
/// Codex also accepts entries such as `{ name = "TOKEN", source = "remote" }`. They are kept,
/// except one that names a permission variable, which could read it from somewhere else.
pub(super) fn forward_permission_env_vars(existing: Option<&Array>) -> Array {
    let mut merged = Array::new();
    for entry in existing.into_iter().flatten() {
        if !is_permission_env_table(entry) {
            merged.push(entry.clone().decorated("", ""));
        }
    }
    for var in CODEX_FW_MCP_ENV_VARS {
        if !merged.iter().any(|entry| entry.as_str() == Some(var)) {
            merged.push(var);
        }
    }
    // Rebuild so the separators are uniform however the original array was written.
    merged.iter().map(|entry| entry.clone().decorated("", "")).collect()
}

pub(super) fn is_permission_env_table(entry: &TomlValue) -> bool {
    entry
        .as_inline_table()
        .and_then(|table| table.get("name"))
        .and_then(TomlValue::as_str)
        .is_some_and(is_permission_env_key)
}

pub(super) fn toml_command_line(server: &dyn TableLike) -> (Option<&str>, Vec<&str>) {
    let args = server
        .get("args")
        .and_then(Item::as_array)
        .map(|args| args.iter().filter_map(TomlValue::as_str).collect())
        .unwrap_or_default();
    (server.get("command").and_then(Item::as_str), args)
}

pub(super) fn table_is_codex_fw_mcp_stdio(name: &str, server: &dyn TableLike) -> bool {
    let (command, args) = toml_command_line(server);
    is_codex_fw_mcp_stdio(name, command, &args)
}

pub(super) fn is_permission_env_key(key: &str) -> bool {
    CODEX_FW_MCP_ENV_VARS
        .iter()
        .any(|blocked| key.eq_ignore_ascii_case(blocked))
}

pub(super) fn toml_table_sets_permission_env(env: &dyn TableLike) -> bool {
    env.iter().any(|(key, _)| is_permission_env_key(key))
}

fn strip_toml_permission_env_keys(env: &mut dyn TableLike) {
    let keys: Vec<String> = env
        .iter()
        .filter(|&(key, _)| is_permission_env_key(key))
        .map(|(key, _)| key.to_owned())
        .collect();
    for key in keys {
        env.remove(&key);
    }
}

fn json_command_line(server: &Map<String, Value>) -> (Option<&str>, Vec<&str>) {
    let args = server
        .get("args")
        .and_then(Value::as_array)
        .map(|args| args.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    (server.get("command").and_then(Value::as_str), args)
}

fn json_is_fw_mcp_stdio(name: &str, server: &Map<String, Value>) -> bool {
    let (command, args) = json_command_line(server);
    is_codex_fw_mcp_stdio(name, command, &args)
}

/// Remove saved limits from a staged `fw-mcp` entry so the injected ones apply. Returns
/// `false` when one is buried in a wrapper's command line, and the entry must be left out.
fn unpin_json_server(name: &str, server: &mut Map<String, Value>) -> bool {
    if !json_is_fw_mcp_stdio(name, server) {
        return true;
    }
    if let Some(env) = server.get_mut("env").and_then(Value::as_object_mut) {
        env.retain(|key, _| !is_permission_env_key(key));
    }
    if let Some(args) = server.get_mut("args").and_then(Value::as_array_mut) {
        let mut keep = keep_without_tool_profile(args.iter().map(Value::as_str)).into_iter();
        args.retain(|_| keep.next().unwrap_or(true));
    }
    let (command, args) = json_command_line(server);
    command_line_override(command, &args).is_none()
}

/// [`unpin_json_server`] for Codex, which must also be told to forward the variables.
fn unpin_codex_server(name: &str, entry: &mut Item) -> bool {
    let Some(server) = entry.as_table_like_mut() else {
        return true;
    };
    if !table_is_codex_fw_mcp_stdio(name, server) {
        return true;
    }
    if let Some(env) = server.get_mut("env").and_then(Item::as_table_like_mut) {
        strip_toml_permission_env_keys(env);
    }
    if let Some(args) = server.get_mut("args").and_then(Item::as_array_mut) {
        let mut keep = keep_without_tool_profile(args.iter().map(TomlValue::as_str)).into_iter();
        args.retain(|_| keep.next().unwrap_or(true));
    }
    let env_vars = forward_permission_env_vars(server.get("env_vars").and_then(Item::as_array));
    server.insert("env_vars", value(env_vars));
    let (command, args) = toml_command_line(server);
    command_line_override(command, &args).is_none()
}

/// Size cap for client JSON read only to check it. `~/.claude.json` also holds project
/// history, so it can outgrow the cap for configs Orbis edits.
const MAX_CHECKED_JSON_BYTES: usize = 64 * 1024 * 1024;

/// The directory a client started in `cwd` sees. Unix reports the real path behind a link.
pub(super) fn launch_dir(cwd: &Path) -> Option<PathBuf> {
    if cfg!(unix)
        && let Ok(real) = std::fs::canonicalize(cwd)
    {
        return Some(real);
    }
    std::path::absolute(cwd).ok()
}

/// Read a client's config the way the client will, following links. `None` when absent.
pub(super) fn read_client_bytes(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let read = || match std::fs::metadata(path) {
        Err(err) if matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => {
            Ok(None)
        }
        Err(err) => Err(err),
        Ok(meta) if !meta.is_file() => Err(storage::invalid("expected regular file")),
        Ok(_) => storage::read_bounded(std::fs::File::open(path)?, MAX_CHECKED_JSON_BYTES).map(Some),
    };
    // The client replaces its config while it runs, and Windows can refuse a read during that.
    read().or_else(|_| {
        std::thread::sleep(std::time::Duration::from_millis(50));
        read()
    })
}

/// Parse a client's JSON config. `comments` accepts `//` and `/* */`, as Gemini does.
fn read_client_json(
    path: &Path,
    comments: bool,
) -> Result<Option<Map<String, Value>>, &'static str> {
    const INVALID: &str = "mcp_json_config_invalid";
    let Some(bytes) = read_client_bytes(path).map_err(|_| "mcp_json_config_unreadable")? else {
        return Ok(None);
    };
    let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    let stripped = if comments {
        Some(strip_jsonc_comments(std::str::from_utf8(text).map_err(|_| INVALID)?))
    } else {
        None
    };
    let text = stripped.as_deref().map_or(text, str::as_bytes);
    let limits = Limits { max_bytes: MAX_CHECKED_JSON_BYTES, ..Limits::default() };
    match parse_strict(text, limits) {
        Ok(Value::Object(root)) => Ok(Some(root)),
        _ => Err(INVALID),
    }
}

/// Refuse a client config that replaces the limits Orbis passes in the environment.
/// Disabled servers count too, because the client can turn one on during the run.
fn check_client_json(root: &Map<String, Value>) -> Result<(), &'static str> {
    const INVALID: &str = "mcp_json_config_invalid";
    const STATIC_ENV: &str = "mcp_json_static_permission_env";
    let sets_permission_env = |table: &Map<String, Value>| {
        table
            .get("env")
            .and_then(Value::as_object)
            .is_some_and(|env| env.keys().any(|key| is_permission_env_key(key)))
    };
    // Claude applies a settings-level `env` to every process it starts.
    if sets_permission_env(root) {
        return Err(STATIC_ENV);
    }
    // Claude saves per-project servers under `projects.<path>` in `.claude.json`.
    let projects = match root.get("projects") {
        None => None,
        Some(projects) => Some(projects.as_object().ok_or(INVALID)?),
    };
    let scopes = std::iter::once(root)
        .chain(projects.into_iter().flat_map(Map::values).filter_map(Value::as_object));
    for scope in scopes {
        let Some(servers) = scope.get("mcpServers") else {
            continue;
        };
        for (name, entry) in servers.as_object().ok_or(INVALID)? {
            let server = entry.as_object().ok_or(INVALID)?;
            if !json_is_fw_mcp_stdio(name, server) {
                continue;
            }
            if sets_permission_env(server) {
                return Err(STATIC_ENV);
            }
            let (command, args) = json_command_line(server);
            match command_line_override(command, &args) {
                Some(StaticOverride::PermissionEnv) => return Err(STATIC_ENV),
                Some(StaticOverride::ToolProfile) => return Err("mcp_json_static_tool_profile"),
                None => {}
            }
        }
    }
    Ok(())
}

/// Every JSON file in which `program` can find MCP servers. Empty for a program that does not
/// read any. `include_user_home` adds the user's own files, wherever the environment puts them.
fn client_json_paths(
    program: &str,
    auth: Option<&Auth>,
    cwd: Option<&Path>,
    include_user_home: bool,
    lookup: impl Fn(&str) -> Option<OsString>,
) -> Vec<PathBuf> {
    const CLAUDE_SETTINGS: [&str; 2] = ["settings.json", "settings.local.json"];
    let dir = |key: &str| lookup(key).filter(|v| !v.is_empty()).map(PathBuf::from);
    let mut homes: Vec<PathBuf> = ["HOME", "USERPROFILE"].into_iter().filter_map(dir).collect();
    if homes.is_empty() {
        homes.extend(std::env::home_dir());
    }
    let mut paths = Vec::new();
    match program_stem(program).as_str() {
        "claude" => {
            if !include_user_home {
                // The staged copy replaces these files.
            } else if let Some(dir) = dir("CLAUDE_CONFIG_DIR") {
                paths.push(dir.join(".claude.json"));
                paths.extend(CLAUDE_SETTINGS.map(|file| dir.join(file)));
            } else {
                for home in &homes {
                    paths.push(Target::Claude.path(home));
                    paths.extend(CLAUDE_SETTINGS.map(|file| home.join(".claude").join(file)));
                }
            }
            for dir in cwd.into_iter().flat_map(Path::ancestors) {
                paths.push(dir.join(".mcp.json"));
                // A home above the project holds the user's settings, handled above.
                if Some(dir) == cwd || !homes.iter().any(|home| home == dir) {
                    paths.extend(CLAUDE_SETTINGS.map(|file| dir.join(".claude").join(file)));
                }
            }
        }
        "agy" | "antigravity" | "gemini" => {
            const FILES: [&str; 5] = [
                "config/mcp_config.json",
                "mcp_config.json",
                "settings.json",
                "antigravity-cli/mcp_config.json",
                "antigravity-cli/settings.json",
            ];
            let mut roots: Vec<PathBuf> = Vec::new();
            if include_user_home {
                if let Some(Auth::StandaloneAgy(home)) = auth {
                    homes.push(home.clone());
                }
                for home in &homes {
                    roots.extend(
                        [".gemini", ".agy/.gemini", ".agy"].map(|folder| home.join(folder)),
                    );
                }
                for key in [
                    "GEMINI_HOME",
                    "GEMINI_CLI_HOME",
                    "ANTIGRAVITY_APP_DATA_DIR",
                    "AGY_HOME",
                    "AGY_CONFIG_DIR",
                ] {
                    if let Some(dir) = dir(key) {
                        roots.extend([dir.join(".gemini"), dir]);
                    }
                }
            }
            roots.extend(cwd.map(|cwd| cwd.join(".gemini")));
            paths.extend(roots.iter().flat_map(|root| FILES.map(|file| root.join(file))));
        }
        _ => {}
    }
    paths
}

/// Check the Claude, Antigravity or Gemini configs a launch will use.
///
/// These clients pass the launch environment to stdio MCP servers unless the config sets the
/// same variable, so `fw-mcp` would run with the saved value instead of the turn's limit.
/// Below full access, a config that sets one, or that cannot be read, stops the launch.
///
/// A staged private home ([`Auth::T3`]) had saved limits removed when it was written, so the
/// user's own files are skipped for it. Project files in `cwd` are read directly by the client
/// and are always checked.
pub(crate) fn validate_standalone_json_mcp(
    program: &str,
    auth: Option<&Auth>,
    cwd: Option<&Path>,
    lookup: impl Fn(&str) -> Option<OsString>,
    effective_access: PermissionMode,
) -> Result<(), &'static str> {
    if effective_access == PermissionMode::FullAccess
        || !matches!(program_stem(program).as_str(), "claude" | "agy" | "antigravity" | "gemini")
    {
        return Ok(());
    }
    // Project files cannot be checked without the launch directory.
    let cwd = cwd.and_then(launch_dir).ok_or("mcp_json_config_unreadable")?;
    let include_user_home = !matches!(auth, Some(Auth::T3 { .. }));
    let mut paths = client_json_paths(program, auth, Some(&cwd), include_user_home, lookup);
    paths.sort();
    paths.dedup();
    let is_claude = program_stem(program) == "claude";
    for path in paths {
        let comments = !is_claude && path.ends_with("settings.json");
        if let Some(root) = read_client_json(&path, comments)? {
            check_client_json(&root)?;
        }
    }
    Ok(())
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
        let mut cloned = server.clone();
        if !unpin_json_server(name, &mut cloned) {
            continue;
        }
        enabled.insert(name.clone(), Value::Object(cloned));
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
