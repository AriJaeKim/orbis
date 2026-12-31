//! Local inference configuration and ownership through an OS child handle.
#![forbid(unsafe_code)]

use crate::{
    inference_transport::transport::read_loopback_health,
    ports::models::DEFAULT_LOCAL_LLM_PORT,
    ports::paths::{has_parent_dir_component, validate_regular_file_path},
    storage::{self, atomic, ensure_dir_no_reparse, read},
};
use chrono::{DateTime, Utc};
use fw_http_proto::{Response, json_response};
use fw_meters::ChildGuard;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs, io,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
    thread,
    time::{Duration, Instant},
};

mod colibri;
mod dflash2;

const CONFIG_FILE: &str = "local-llm.json";
pub(crate) const MAX_CONFIG_BYTES: usize = 16 * 1024;
const LOCAL_LLM_HEALTH_TIMEOUT_MS: u64 = 600;
const LOCAL_LLM_STOP_TIMEOUT_MS: u64 = 3_000;
const LOCAL_LLM_STATUS_CACHE_TTL_SECS: u64 = 5;
#[cfg(windows)]
const WINDOWS_CONNECT_TIMEOUT_MS: u64 = 150;
const STOP_POLL_INTERVAL_MS: u64 = 35;
const MAX_HEALTH_BODY_BYTES: usize = 4 * 1024;
const MAX_DISCOVERY_DEPTH: usize = 8;
const MAX_DISCOVERY_ENTRIES: usize = 4_096;
const MAX_ALIAS_BYTES: usize = 128;
const FIRST_GGUF_SHARD: &str = "00001";
const GGUF_SHARD_NUMBER_WIDTH: usize = FIRST_GGUF_SHARD.len();
const DEFAULT_HOST: &str = "127.0.0.1";

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct Config {
    binary_path: Option<PathBuf>,
    model_path: Option<PathBuf>,
    host: String,
    port: u16,
    alias: Option<String>,
    extra_args: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dflash2: Option<dflash2::Settings>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            binary_path: None,
            model_path: None,
            host: DEFAULT_HOST.into(),
            port: DEFAULT_LOCAL_LLM_PORT,
            alias: None,
            extra_args: Vec::new(),
            dflash2: None,
        }
    }
}

impl Config {
    fn validate(&self) -> Result<(), &'static str> {
        if !matches!(self.host.as_str(), "127.0.0.1" | "localhost" | "::1") {
            return Err("Choose 127.0.0.1, localhost, or ::1 for Host.");
        }
        if self.port == 0 {
            return Err("Choose a port from 1 to 65535.");
        }
        if self.alias.as_ref().is_some_and(|alias| {
            alias.trim().is_empty()
                || alias.len() > MAX_ALIAS_BYTES
                || alias.chars().any(char::is_control)
        }) {
            return Err("Enter a non-empty alias of at most 128 bytes, or clear it.");
        }
        validate_extra_args(&self.extra_args)?;
        dflash2::validate(self)?;
        for (path, kind) in [
            (self.binary_path.as_deref(), FileKind::Binary),
            (self.model_path.as_deref(), FileKind::Model),
        ] {
            if path.is_some_and(|path| !kind.valid_path_shape(path)) {
                return Err(kind.path_error());
            }
        }
        Ok(())
    }
}

fn validate_extra_args(args: &[String]) -> Result<(), &'static str> {
    if args.iter().any(|arg| {
        arg.trim().is_empty()
            || arg
                .chars()
                .any(|c| c.is_control() || ";&|<>`$\"'^%!*?()[]{}~".contains(c))
    }) {
        return Err(
            "Enter one argument per line. Control characters and shell metacharacters are forbidden.",
        );
    }
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        // Limit this field to model tuning. llama.cpp also has options for
        // alternate listeners, config files, downloads and spawning tools.
        match arg {
            "--jinja" | "--no-jinja" | "--no-mmap" | "--mmap" | "--mlock" | "--no-host"
            | "--no-kv-offload" | "--kv-offload" | "--no-warmup" | "--warmup" => {}
            "-ngl" | "--gpu-layers" | "--n-gpu-layers" | "-c" | "--ctx-size" | "-t"
            | "--threads" | "-tb" | "--threads-batch" | "-b" | "--batch-size" | "-ub"
            | "--ubatch-size" | "-np" | "--parallel" | "-fa" | "--flash-attn" | "-ctk"
            | "--cache-type-k" | "-ctv" | "--cache-type-v" | "--fit" | "-sm" | "--split-mode"
            | "-ts" | "--tensor-split" | "-mg" | "--main-gpu" | "--device" | "-dev" | "-ot"
            | "--override-tensor" | "-lm" | "--load-method" | "--reasoning"
            | "--reasoning-budget" | "--temp" | "--top-k" | "--top-p" | "--min-p"
            | "--repeat-penalty" | "-n" | "--n-predict" | "--cache-ram" | "--ctx-checkpoints"
            | "-lv" | "--verbosity" => {
                // A value may be negative (for example -1). A flag always starts
                // with a letter or a second dash and cannot be consumed as a value.
                let value = args.next().unwrap_or_default();
                if value.trim() != value
                    || value.is_empty()
                    || value.strip_prefix('-').is_some_and(|rest| {
                        !rest.starts_with(|c: char| c.is_ascii_digit() || c == '.')
                    })
                {
                    return Err("A llama-server tuning option is missing its value.");
                }
            }
            _ => {
                return Err(
                    "Use supported llama-server tuning options such as -ngl, -c, -t, or --parallel. Set Host, Port, Model, and Alias in their own fields.",
                );
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum FileKind {
    Binary,
    Model,
}

impl FileKind {
    fn matches(self, path: &Path) -> bool {
        match self {
            Self::Binary => path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    if cfg!(windows) {
                        name.eq_ignore_ascii_case("llama-server.exe")
                    } else {
                        name == "llama-server"
                    }
                }),
            Self::Model => {
                path.extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("gguf"))
                    && path
                        .file_stem()
                        .and_then(|stem| stem.to_str())
                        .is_some_and(first_gguf)
            }
        }
    }

    fn valid_path_shape(self, path: &Path) -> bool {
        #[cfg(windows)]
        if !matches!(
            path.components().next(),
            Some(std::path::Component::Prefix(prefix))
                if matches!(prefix.kind(), std::path::Prefix::Disk(_))
        ) {
            return false;
        }
        path.is_absolute()
            && !has_parent_dir_component(path)
            && path
                .to_str()
                .is_some_and(|s| !s.chars().any(char::is_control))
            && self.matches(path)
    }

    fn valid_path(self, path: &Path) -> bool {
        self.valid_path_shape(path) && validate_regular_file_path(path).is_ok()
    }

    fn path_error(self) -> &'static str {
        match self {
            Self::Binary => "Choose the absolute path to a regular local llama-server executable.",
            Self::Model => {
                "Choose the absolute path to a regular local .gguf file. For split models, choose the first shard."
            }
        }
    }
}

fn first_gguf(stem: &str) -> bool {
    let Some((before_total, total)) = stem.rsplit_once("-of-") else {
        return true;
    };
    let Some((_, shard)) = before_total.rsplit_once('-') else {
        return true;
    };
    let is_shard_number = |value: &str| {
        value.len() == GGUF_SHARD_NUMBER_WIDTH && value.bytes().all(|b| b.is_ascii_digit())
    };
    !is_shard_number(shard) || !is_shard_number(total) || shard == FIRST_GGUF_SHARD
}

fn discover(root: PathBuf, kind: FileKind) -> Option<PathBuf> {
    storage::verify_dir_no_reparse(&root).ok()?;
    let mut dirs = vec![(root, 0)];
    let mut entries_left = MAX_DISCOVERY_ENTRIES;
    let mut first = None;
    while let Some((dir, depth)) = dirs.pop() {
        for entry in fs::read_dir(dir).ok()? {
            entries_left = entries_left.checked_sub(1)?;
            let entry = entry.ok()?;
            let meta = fs::symlink_metadata(entry.path()).ok()?;
            if storage::is_reparse_or_symlink(&meta) {
                continue;
            }
            let path = entry.path();
            if meta.is_dir() && depth < MAX_DISCOVERY_DEPTH {
                dirs.push((path, depth + 1));
            } else if meta.is_file()
                && kind.matches(&path)
                && (!matches!(kind, FileKind::Model) || dflash2::allowed_target(&path))
                && first.as_ref().is_none_or(|selected| &path < selected)
            {
                first = Some(path);
            }
        }
    }
    first.filter(|path| kind.valid_path(path))
}

#[cfg(target_os = "macos")]
const BREW_PREFIXES: [&str; 2] = ["/opt/homebrew", "/usr/local"];

// Homebrew links bin/llama-server into a versioned Cellar. Resolve only
// this known link and validate the final regular file, never arbitrary PATH.
#[cfg(target_os = "macos")]
fn brew_server(prefix: &Path) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let path = prefix.join("bin/llama-server").canonicalize().ok()?;
    let cellar = prefix.join("Cellar/llama.cpp");
    if !path.starts_with(cellar) || !FileKind::Binary.valid_path(&path) {
        return None;
    }
    (path.metadata().ok()?.permissions().mode() & 0o111 != 0).then_some(path)
}

#[cfg(target_os = "macos")]
fn resolve_brew_link(path: &Path, prefixes: &[&str]) -> Option<PathBuf> {
    prefixes
        .iter()
        .map(Path::new)
        .find(|prefix| path == prefix.join("bin/llama-server"))
        .and_then(brew_server)
}

struct Files {
    binary: Option<PathBuf>,
    model: Option<PathBuf>,
}

impl Files {
    fn resolve(root: &Path, config: &Config) -> Self {
        let binary = config
            .binary_path
            .clone()
            .or_else(|| discover(root.join("tools").join("llama-cpp"), FileKind::Binary));
        #[cfg(target_os = "macos")]
        let binary = match binary {
            Some(path) => Some(resolve_brew_link(&path, &BREW_PREFIXES).unwrap_or(path)),
            None => BREW_PREFIXES
                .into_iter()
                .find_map(|p| brew_server(Path::new(p))),
        };
        Self {
            binary,
            model: config
                .model_path
                .clone()
                .or_else(|| discover(root.join("models"), FileKind::Model)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Endpoint {
    address: SocketAddr,
    localhost: bool,
}

impl Endpoint {
    fn from_config(config: &Config) -> Self {
        // Bind a literal IP even when the saved host is localhost. This avoids
        // relying on the host's DNS or hosts file for the listener address.
        let address = if config.host == "::1" {
            SocketAddr::from((Ipv6Addr::LOCALHOST, config.port))
        } else {
            SocketAddr::from((Ipv4Addr::LOCALHOST, config.port))
        };
        Self {
            address,
            localhost: config.host == "localhost",
        }
    }

    fn connect(self, deadline: Instant) -> io::Result<Option<(TcpStream, SocketAddr)>> {
        let alternate = self
            .localhost
            .then(|| SocketAddr::from((Ipv6Addr::LOCALHOST, self.address.port())));
        for address in std::iter::once(self.address).chain(alternate) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            #[cfg(windows)]
            let remaining = remaining.min(Duration::from_millis(WINDOWS_CONNECT_TIMEOUT_MS));
            match TcpStream::connect_timeout(&address, remaining) {
                Ok(stream) => return Ok(Some((stream, address))),
                Err(err) if err.kind() == io::ErrorKind::ConnectionRefused => {}
                #[cfg(windows)]
                Err(err)
                    if err.kind() == io::ErrorKind::TimedOut
                        && std::net::TcpListener::bind(address).is_ok() =>
                {
                    // Winsock can keep retrying a refused connection for seconds.
                    // Successfully claiming the exact listener address verifies
                    // it is available. An unsuccessful bind stays unverified.
                }
                Err(err)
                    if address.is_ipv6()
                        && self.localhost
                        && matches!(
                            err.kind(),
                            io::ErrorKind::AddrNotAvailable | io::ErrorKind::Unsupported
                        ) => {}
                Err(err) => return Err(err),
            }
        }
        Ok(None)
    }

    fn probe(self) -> Probe {
        let deadline = Instant::now() + Duration::from_millis(LOCAL_LLM_HEALTH_TIMEOUT_MS);
        let (mut stream, address) = match self.connect(deadline) {
            Ok(Some(connection)) => connection,
            Ok(None) => return Probe::Closed,
            Err(_) => return Probe::Unverified,
        };
        let Ok(response) =
            read_loopback_health(&mut stream, address, deadline, MAX_HEALTH_BODY_BYTES)
        else {
            return Probe::Unverified;
        };
        let Ok(body) = serde_json::from_slice::<Value>(&response.body) else {
            return Probe::Unverified;
        };
        match response.status {
            200 if body["status"] == "ok" => Probe::Healthy,
            503 if body["error"]["type"] == "unavailable_error"
                && body["error"]["message"] == "Loading model" =>
            {
                Probe::Loading
            }
            _ => Probe::Unverified,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Probe {
    Healthy,
    Loading,
    Closed,
    Unverified,
}

struct Managed {
    // Owns the kill-on-close Windows job (Unix process group) and reaps on drop.
    child: ChildGuard,
    pid: u32,
    endpoint: Endpoint,
    started_at: DateTime<Utc>,
    model_name: String,
    runtime: &'static str,
}

#[derive(Clone, Debug)]
struct ManagedSnapshot {
    pid: u32,
    endpoint: Endpoint,
    started_at: DateTime<Utc>,
    model_name: String,
    runtime: &'static str,
}

#[derive(Clone, Debug, Default)]
struct StateSnapshot {
    managed: Option<ManagedSnapshot>,
    unexpected_exit: bool,
}

#[derive(Default)]
struct State {
    managed: Option<Managed>,
    unexpected_exit: bool,
}

impl State {
    fn refresh_child(&mut self) -> io::Result<()> {
        if let Some(managed) = &mut self.managed
            && let Some(exit) = managed.child.try_wait_exited()?
        {
            self.managed = None;
            self.unexpected_exit = !exit.success();
        }
        Ok(())
    }

    fn snapshot(&self) -> StateSnapshot {
        StateSnapshot {
            managed: self.managed.as_ref().map(|process| ManagedSnapshot {
                pid: process.pid,
                endpoint: process.endpoint,
                started_at: process.started_at,
                model_name: process.model_name.clone(),
                runtime: process.runtime,
            }),
            unexpected_exit: self.unexpected_exit,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct ConfigFingerprint {
    exists: bool,
    len: u64,
    modified: Option<std::time::SystemTime>,
}

impl ConfigFingerprint {
    fn of(path: &Path) -> Self {
        match fs::metadata(path) {
            Ok(meta) => Self {
                exists: true,
                len: meta.len(),
                modified: meta.modified().ok(),
            },
            Err(_) => Self {
                exists: false,
                len: 0,
                modified: None,
            },
        }
    }
}

#[derive(Clone)]
struct StatusCacheEntry {
    root: PathBuf,
    config_fp: ConfigFingerprint,
    generation: u64,
    cached_at: Instant,
    value: Value,
}

#[derive(Default)]
struct StatusCache {
    generation: u64,
    entry: Option<StatusCacheEntry>,
}

#[derive(Default)]
pub(crate) struct LocalLlm {
    state: Mutex<State>,
    status_cache: Mutex<StatusCache>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Status,
    Start,
    Stop,
    Config,
}

#[derive(Debug)]
struct ApiError(u16, &'static str, &'static str);

#[cfg(test)]
mod tests;

include!("local_llm/lifecycle.rs");
