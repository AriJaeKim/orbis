//! Read the Codex configs a launch will use and forward the turn's limits to `fw-mcp`.
//!
//! Codex merges `<dir>/.codex/config.toml` from the project root down to the working directory
//! over the user's own `config.toml`, but only for directories the user config trusts.

use super::{
    Target,
    config::{Config, read_config},
    stage::{
        CODEX_FW_MCP_ENV_VARS, StaticOverride, command_line_override, forward_permission_env_vars,
        is_permission_env_table, launch_dir, read_client_bytes, table_is_codex_fw_mcp_stdio,
        toml_command_line, toml_table_sets_permission_env,
    },
};
use crate::storage;
use fw_contract::work::PermissionMode;
use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};
use toml_edit::{DocumentMut, Item, Table, TableLike, Value as TomlValue};

const UNREADABLE: &str = "codex_mcp_config_unreadable";
const INVALID: &str = "codex_mcp_config_invalid";
const MAX_GIT_FILE_BYTES: usize = 64 * 1024;

fn is_codex_override_safe_server_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn parse(bytes: Option<&[u8]>) -> Result<DocumentMut, &'static str> {
    match Config::parse(Target::Codex, bytes) {
        Ok(Config::Toml(doc)) => Ok(doc),
        _ => Err(INVALID),
    }
}

/// A missing user config is empty. A redirected one is refused, as when Orbis edits it.
fn read_user_config(path: &Path) -> Result<DocumentMut, &'static str> {
    let original = read_config(path).map_err(|_| UNREADABLE)?;
    parse(original.as_ref().map(|original| original.bytes.as_slice()))
}

/// Every enabled `fw-mcp` server, sorted by name. An error if one saves its own limits.
fn checked_fw_mcp_servers(doc: &DocumentMut) -> Result<Vec<(&str, &dyn TableLike)>, &'static str> {
    let Some(servers) = doc.get("mcp_servers") else {
        return Ok(Vec::new());
    };
    let mut found = Vec::new();
    for (name, entry) in servers.as_table_like().ok_or(INVALID)?.iter() {
        let server = entry.as_table_like().ok_or(INVALID)?;
        if !server
            .get("enabled")
            .and_then(Item::as_bool)
            .unwrap_or(true)
            || !table_is_codex_fw_mcp_stdio(name, server)
        {
            continue;
        }
        if server
            .get("env")
            .and_then(Item::as_table_like)
            .is_some_and(toml_table_sets_permission_env)
        {
            return Err("codex_mcp_static_permission_env");
        }
        let (command, args) = toml_command_line(server);
        match command_line_override(command, &args) {
            Some(StaticOverride::PermissionEnv) => return Err("codex_mcp_static_permission_env"),
            Some(StaticOverride::ToolProfile) => return Err("codex_mcp_static_tool_profile"),
            None => {}
        }
        found.push((name, server));
    }
    found.sort_by_key(|(name, _)| *name);
    Ok(found)
}

/// Build `-c mcp_servers.<name>.env_vars=[...]` for every enabled `fw-mcp` server that does
/// not already forward both variables. `-c` cannot address a dotted server name.
fn forwarding_args(doc: &DocumentMut) -> Result<Vec<String>, &'static str> {
    let mut out = Vec::new();
    for (name, server) in checked_fw_mcp_servers(doc)? {
        let existing = match server.get("env_vars") {
            None => None,
            Some(item) => Some(item.as_array().ok_or(INVALID)?),
        };
        if existing.is_some_and(|vars| {
            !vars.iter().any(is_permission_env_table)
                && CODEX_FW_MCP_ENV_VARS
                    .iter()
                    .all(|required| vars.iter().any(|var| var.as_str() == Some(*required)))
        }) {
            continue;
        }
        if !is_codex_override_safe_server_name(name) {
            return Err("codex_mcp_unaddressable_server");
        }
        let rendered: Vec<String> = forward_permission_env_vars(existing)
            .iter()
            .map(|entry| entry.clone().decorated("", "").to_string())
            .collect();
        let rendered = rendered.join(",");
        // The override is one command-line argument.
        if rendered.contains(char::is_control) {
            return Err(INVALID);
        }
        out.push("-c".to_owned());
        out.push(format!("mcp_servers.{name}.env_vars=[{rendered}]"));
    }
    Ok(out)
}

/// Codex merges tables key by key. Any other value, arrays included, replaces the earlier one.
fn merge_table(base: &mut dyn TableLike, layer: &dyn TableLike) {
    for (key, item) in layer.iter() {
        if let Some(layer) = item.as_table_like()
            && let Some(base) = base.get_mut(key).and_then(Item::as_table_like_mut)
        {
            merge_table(base, layer);
        } else {
            base.insert(key, item.clone());
        }
    }
}

fn merge_servers(base: &mut DocumentMut, layer: &DocumentMut) {
    let mut servers = Table::new();
    if let Some(item) = layer.get("mcp_servers") {
        servers.insert("mcp_servers", item.clone());
    }
    merge_table(base.as_table_mut(), &servers);
}

/// Whether `dir` is a Git checkout: `.git` is a linked worktree's file, or a directory with a
/// `HEAD`. An empty `.git` directory is not one.
fn is_git_checkout(dir: &Path) -> bool {
    let git = dir.join(".git");
    git.is_file() || git.join("HEAD").is_file()
}

/// The nearest directory holding a project marker (`.git` unless configured), else `cwd`.
fn project_root<'a>(cwd: &'a Path, user: &DocumentMut) -> &'a Path {
    let markers: Vec<&str> = match user.get("project_root_markers").and_then(Item::as_array) {
        Some(markers) => markers.iter().filter_map(TomlValue::as_str).collect(),
        None => vec![".git"],
    };
    cwd.ancestors()
        .find(|dir| {
            markers.iter().any(|marker| match *marker {
                ".git" => is_git_checkout(dir),
                marker => dir.join(marker).exists(),
            })
        })
        .unwrap_or(cwd)
}

/// The path written in one of Git's one-line link files.
fn read_git_link(file: &Path, prefix: &str) -> Option<PathBuf> {
    let bytes = storage::read_bounded(fs::File::open(file).ok()?, MAX_GIT_FILE_BYTES).ok()?;
    let path = std::str::from_utf8(&bytes)
        .ok()?
        .trim()
        .strip_prefix(prefix)?
        .trim();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

fn is_same_path(left: &Path, right: &Path) -> bool {
    matches!((fs::canonicalize(left), fs::canonicalize(right)), (Ok(l), Ok(r)) if l == r)
}

/// The checkout that contains `cwd`, or the main checkout when that is a linked worktree.
///
/// A linked worktree counts only when its Git directory points back to it and to the main
/// checkout's `.git`, so a hand-written `.git` file cannot borrow another project's trust.
pub(crate) fn main_checkout(cwd: &Path) -> Option<PathBuf> {
    let root = cwd.ancestors().find(|dir| is_git_checkout(dir))?;
    let git_file = root.join(".git");
    if !git_file.is_file() {
        return Some(root.to_path_buf());
    }
    // `<main>/.git/worktrees/<name>`
    let git_dir = root.join(read_git_link(&git_file, "gitdir:")?);
    let worktrees = git_dir.parent().filter(|dir| dir.ends_with("worktrees"))?;
    let common = worktrees.parent().filter(|dir| dir.ends_with(".git"))?;
    let back = git_dir.join(read_git_link(&git_dir.join("gitdir"), "")?);
    let shared = git_dir.join(read_git_link(&git_dir.join("commondir"), "")?);
    if !is_same_path(&back, &git_file) || !is_same_path(&shared, common) {
        return None;
    }
    common.parent().map(Path::to_path_buf)
}

/// Path spellings Codex accepts as a `[projects]` key. Windows ignores case but not slashes.
fn trust_keys(dir: &Path) -> Vec<String> {
    let fold = |path: &Path| {
        let text = path.to_string_lossy();
        if cfg!(windows) {
            let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
            text.replace('/', "\\").to_ascii_lowercase()
        } else {
            text.into_owned()
        }
    };
    fs::canonicalize(dir)
        .iter()
        .map(PathBuf::as_path)
        .chain([dir])
        .map(fold)
        .collect()
}

/// The trust saved for exactly `dir`, or `None` when the user config has no entry for it.
fn saved_trust(user: &DocumentMut, dir: &Path) -> Option<bool> {
    let projects = user.get("projects")?.as_table_like()?;
    trust_keys(dir).iter().find_map(|wanted| {
        projects.iter().find_map(|(key, project)| {
            // Codex does not match a saved key that starts with `\\?\`.
            let matches = if cfg!(windows) {
                key.to_ascii_lowercase() == *wanted
            } else {
                key == wanted
            };
            let level = project.as_table_like()?.get("trust_level")?.as_str()?;
            matches.then_some(level == "trusted")
        })
    })
}

/// Check every config the launch could load and build its forwarding arguments.
///
/// Project configs are checked even when Codex does not trust them, so a refusal does not
/// depend on trust. Forwarding covers only trusted ones: Codex will not start when `-c` names
/// a server it did not load.
fn layered_args(user_config: &Path, cwd: &Path) -> Result<Vec<String>, &'static str> {
    let user = read_user_config(user_config)?;
    checked_fw_mcp_servers(&user)?;
    let cwd = launch_dir(cwd).ok_or(UNREADABLE)?;
    let root = project_root(&cwd, &user);
    let root_trust = saved_trust(&user, root)
        .or_else(|| main_checkout(&cwd).and_then(|main| saved_trust(&user, &main)))
        .unwrap_or(false);

    let mut dirs: Vec<&Path> = cwd
        .ancestors()
        .take_while(|dir| dir.starts_with(root))
        .collect();
    dirs.reverse();
    let (mut every, mut loaded) = (user.clone(), user.clone());
    for dir in dirs {
        let path = Target::Codex.path(dir);
        let Some(bytes) = read_client_bytes(&path).map_err(|_| UNREADABLE)? else {
            continue;
        };
        let layer = parse(Some(&bytes))?;
        checked_fw_mcp_servers(&layer)?;
        merge_servers(&mut every, &layer);
        if saved_trust(&user, dir).unwrap_or(root_trust) {
            merge_servers(&mut loaded, &layer);
        }
    }
    // One file can name the server and another can add the setting.
    checked_fw_mcp_servers(&every)?;
    forwarding_args(&loaded)
}

/// The user configs to check. The first is the one Codex reads.
fn user_config_paths(lookup: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let dir = |key: &str| lookup(key).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(codex_home) = dir("CODEX_HOME") {
        return vec![codex_home.join("config.toml")];
    }
    let [first, second] = if cfg!(windows) {
        ["USERPROFILE", "HOME"]
    } else {
        ["HOME", "USERPROFILE"]
    };
    // `home_dir` reads the first variable itself, so it only adds something when that is unset.
    let mut paths: Vec<PathBuf> = Vec::new();
    for home in dir(first)
        .or_else(std::env::home_dir)
        .into_iter()
        .chain(dir(second))
    {
        let path = Target::Codex.path(&home);
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths
}

/// Codex `-c` arguments that forward the turn's limits to every `fw-mcp` server it will load
/// from `cwd`.
///
/// Below full access, a config that cannot be read or parsed, saves its own limits, or names
/// a server `-c` cannot address stops the launch. A missing config does not.
pub(crate) fn codex_fw_mcp_env_var_args_from_env(
    lookup: impl Fn(&str) -> Option<OsString>,
    cwd: Option<&Path>,
    effective_access: PermissionMode,
) -> Result<Vec<String>, &'static str> {
    let resolved = (|| {
        let paths = user_config_paths(lookup);
        let (active, others) = paths.split_first().ok_or(UNREADABLE)?;
        for path in others {
            checked_fw_mcp_servers(&read_user_config(path)?)?;
        }
        layered_args(active, cwd.ok_or(UNREADABLE)?)
    })();
    match resolved {
        Err(code) if effective_access != PermissionMode::FullAccess => Err(code),
        resolved => Ok(resolved.unwrap_or_default()),
    }
}
