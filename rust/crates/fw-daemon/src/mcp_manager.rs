//! Authenticated management of user-level MCP registrations in local CLI configs.

use crate::browser_url_policy::EgressPolicy;
use fw_core::json::{Limits, parse_strict};
use fw_http_proto::{Head, Response, SCHEMA_VERSION, error, json_response};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Mutex,
};

mod codex_layers;
pub(crate) use codex_layers::main_checkout;
mod config;
#[cfg(test)]
mod permission_tests;
mod stage;
#[cfg(test)]
mod tests;

pub(crate) use codex_layers::codex_fw_mcp_env_var_args_from_env;
pub(crate) use stage::{stage_enabled_for_provider, validate_standalone_json_mcp};

pub(crate) const COLLECTION: &str = "/v1/mcp";
pub(crate) const SERVERS: &str = "/v1/mcp/servers";
pub(crate) const SERVER_PREFIX: &str = "/v1/mcp/servers/";
pub(crate) const MAX_BODY_BYTES: usize = 64 * 1024;
pub(crate) const REDACTED_VALUE: &str = "***";

const MAX_CONFIG_BYTES: usize = 4 * 1024 * 1024;
const MAX_COMMAND_BYTES: usize = 1024;
const MAX_URL_BYTES: usize = 2048;
const MAX_ARGS: usize = 64;
const MAX_ARG_BYTES: usize = 4096;
const MAX_ENV_ENTRIES: usize = 64;
const MAX_ENV_KEY_BYTES: usize = 128;
const MAX_ENV_VAL_BYTES: usize = 8192;
const MAX_HEADER_ENTRIES: usize = 32;
const MAX_HEADER_KEY_BYTES: usize = 128;
const MAX_HEADER_VAL_BYTES: usize = 4096;

static CONFIG_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Target {
    Claude,
    ClaudeSettings,
    Codex,
    Antigravity,
}

impl Target {
    pub(crate) const ALL: [Self; 4] = [
        Self::Claude,
        Self::ClaudeSettings,
        Self::Codex,
        Self::Antigravity,
    ];

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::ClaudeSettings => "claude-settings",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
        }
    }

    pub(crate) fn path(self, home: &Path) -> PathBuf {
        home.join(match self {
            Self::Claude => ".claude.json",
            Self::ClaudeSettings => ".claude/settings.json",
            Self::Codex => ".codex/config.toml",
            Self::Antigravity => ".gemini/config/mcp_config.json",
        })
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Transport {
    #[default]
    Stdio,
    Http,
    Sse,
}

impl Transport {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::Http => "http",
            Self::Sse => "sse",
        }
    }
}

fn default_enabled() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Upsert {
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) transport: Transport,
    #[serde(default)]
    pub(crate) command: Option<String>,
    #[serde(default)]
    pub(crate) args: Vec<String>,
    #[serde(default)]
    pub(crate) url: Option<String>,
    #[serde(default)]
    pub(crate) headers: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) env: BTreeMap<String, String>,
    #[serde(default = "default_enabled")]
    pub(crate) enabled: bool,
    pub(crate) targets: Vec<Target>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Patch {
    pub(crate) enabled: bool,
    #[serde(default)]
    pub(crate) targets: Option<Vec<Target>>,
}

pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !matches!(name, "." | "..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn distinct_targets(targets: &[Target]) -> bool {
    !targets.is_empty() && targets.iter().collect::<BTreeSet<_>>().len() == targets.len()
}

pub(crate) fn valid_command(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed != raw
        || raw.len() > MAX_COMMAND_BYTES
        || raw.chars().any(char::is_control)
        || raw.contains([
            '|', '&', ';', '<', '>', '"', '\'', '`', '$', '%', '*', '?', '(', ')', '{', '}',
        ])
        || raw
            .as_bytes()
            .get(..2)
            .is_some_and(|b| matches!(b, [b'\\' | b'/', b'\\' | b'/']))
    {
        return false;
    }
    let Some(file) = Path::new(raw).file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    if file.is_empty() || file.ends_with([' ', '.']) || file.starts_with('-') {
        return false;
    }
    let lower = file.to_ascii_lowercase();
    if lower.ends_with(".bat")
        || lower.ends_with(".cmd")
        || lower.ends_with(".ps1")
        || lower.ends_with(".vbs")
    {
        return false;
    }
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    !matches!(
        stem,
        "cmd"
            | "powershell"
            | "pwsh"
            | "sh"
            | "bash"
            | "dash"
            | "zsh"
            | "fish"
            | "ksh"
            | "csh"
            | "tcsh"
            | "wscript"
            | "cscript"
    )
}

pub(crate) fn valid_url(url: &str) -> bool {
    if url.is_empty()
        || url.len() > MAX_URL_BYTES
        || url.contains('\\')
        || url.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return false;
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    match scheme {
        "https" => fw_http_proto::parse_authority(authority)
            .is_some_and(|a| EgressPolicy::Endpoint.check_host_text(&a.name).is_ok()),
        "http" => fw_http_proto::is_strict_loopback_host(Some(authority)),
        _ => false,
    }
}

fn valid_env(env: &BTreeMap<String, String>) -> bool {
    env.len() <= MAX_ENV_ENTRIES
        && env.iter().all(|(key, value)| {
            !key.is_empty()
                && key.len() <= MAX_ENV_KEY_BYTES
                && !key.contains('=')
                && !key.chars().any(|c| c.is_control() || c.is_whitespace())
                && value.len() <= MAX_ENV_VAL_BYTES
                && !value.contains('\0')
        })
}

fn valid_header_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_HEADER_KEY_BYTES
        && name.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

fn valid_headers(headers: &BTreeMap<String, String>) -> bool {
    headers.len() <= MAX_HEADER_ENTRIES
        && headers.iter().all(|(key, value)| {
            valid_header_name(key)
                && value.len() <= MAX_HEADER_VAL_BYTES
                && !value.chars().any(char::is_control)
        })
}

fn parse_upsert(bytes: &[u8]) -> Option<Upsert> {
    let request = parse_strict(
        bytes,
        Limits {
            max_bytes: MAX_BODY_BYTES,
            ..Limits::default()
        },
    )
    .ok()?;
    let input: Upsert = serde_json::from_value(request).ok()?;
    if !valid_name(&input.name)
        || !distinct_targets(&input.targets)
        || !valid_env(&input.env)
        || !valid_headers(&input.headers)
    {
        return None;
    }
    let transport_ok = match input.transport {
        Transport::Stdio => {
            input.url.as_deref().is_none_or(str::is_empty)
                && input.headers.is_empty()
                && input.command.as_deref().is_some_and(valid_command)
                && input.args.len() <= MAX_ARGS
                && input
                    .args
                    .iter()
                    .all(|arg| arg.len() <= MAX_ARG_BYTES && !arg.contains(['\0', '\r', '\n']))
        }
        Transport::Http | Transport::Sse => {
            input.command.as_deref().is_none_or(str::is_empty)
                && input.args.is_empty()
                && input.url.as_deref().is_some_and(valid_url)
        }
    };
    transport_ok.then_some(input)
}

fn parse_patch(bytes: &[u8]) -> Option<Patch> {
    let request = parse_strict(
        bytes,
        Limits {
            max_bytes: MAX_BODY_BYTES,
            ..Limits::default()
        },
    )
    .ok()?;
    let patch: Patch = serde_json::from_value(request).ok()?;
    if let Some(targets) = &patch.targets
        && !distinct_targets(targets)
    {
        return None;
    }
    Some(patch)
}

// DELETE uses the same optional filter as GET because the daemon's DELETE requests are bodyless.
fn query_targets(query: Option<&str>) -> Option<Vec<Target>> {
    let Some(query) = query.filter(|q| !q.is_empty()) else {
        return Some(Target::ALL.to_vec());
    };
    let targets: Vec<_> = query
        .strip_prefix("targets=")?
        .split(',')
        .map(|id| Target::ALL.into_iter().find(|target| target.id() == id))
        .collect::<Option<_>>()?;
    distinct_targets(&targets).then_some(targets)
}

pub(crate) fn redact_map<'a>(keys: impl Iterator<Item = &'a str>) -> Map<String, Value> {
    keys.map(|key| (key.to_owned(), Value::from(REDACTED_VALUE)))
        .collect()
}

// Commands, URLs and headers can also embed credentials. Only return inventory metadata.
pub(crate) fn summary(
    target: Target,
    name: &str,
    transport: &str,
    enabled: bool,
    env: Map<String, Value>,
    headers: Map<String, Value>,
) -> Value {
    json!({
        "target": target.id(),
        "name": name,
        "transport": transport,
        "enabled": enabled,
        "env": env,
        "headers": headers,
    })
}

fn list(home: &Path, targets: Vec<Target>) -> Value {
    let mut servers = Vec::new();
    let mut errors = Vec::new();
    for target in targets {
        let entries = config::read_config(&target.path(home)).and_then(|file| {
            config::Config::parse(target, file.as_ref().map(|f| f.bytes.as_slice()))?.list(target)
        });
        match entries {
            Ok(entries) => servers.extend(entries),
            Err(err) => errors.push(json!({"target": target.id(), "code": err.code()})),
        }
    }
    json!({"schema_version": SCHEMA_VERSION, "servers": servers, "errors": errors})
}

pub(crate) fn respond(head: &Head<'_>, name: Option<&str>) -> Response {
    let Some(home) = std::env::home_dir().filter(|path| path.is_absolute()) else {
        return error(503, "provider_config_unavailable");
    };
    respond_in(&home, head, name)
}

fn respond_in(home: &Path, head: &Head<'_>, name: Option<&str>) -> Response {
    let _guard = CONFIG_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let result = match head.method {
        "GET" => {
            let Some(targets) = query_targets(head.query) else {
                return error(400, "invalid_mcp_targets");
            };
            return json_response(200, &list(home, targets));
        }
        "POST" => {
            if head.query.is_some_and(|q| !q.is_empty()) {
                return error(400, "unknown_query_parameter");
            }
            let Some(input) = parse_upsert(head.body) else {
                return error(400, "invalid_mcp_server");
            };
            config::update(home, &input.targets, &input.name, Some(&input))
        }
        "PATCH" => {
            if head.query.is_some_and(|q| !q.is_empty()) {
                return error(400, "unknown_query_parameter");
            }
            let Some(name) = name.filter(|name| valid_name(name)) else {
                return error(400, "invalid_mcp_server_name");
            };
            let Some(patch) = parse_patch(head.body) else {
                return error(400, "invalid_mcp_server");
            };
            let targets = patch.targets.as_deref().unwrap_or(&Target::ALL);
            config::patch_enabled(home, targets, name, patch.enabled)
        }
        "DELETE" => {
            let Some(name) = name.filter(|name| valid_name(name)) else {
                return error(400, "invalid_mcp_server_name");
            };
            let Some(targets) = query_targets(head.query) else {
                return error(400, "invalid_mcp_targets");
            };
            config::update(home, &targets, name, None)
        }
        _ => unreachable!("MCP route methods are checked during preflight"),
    };
    match result {
        Ok(body) => json_response(200, &body),
        Err(err) => err.response(),
    }
}
