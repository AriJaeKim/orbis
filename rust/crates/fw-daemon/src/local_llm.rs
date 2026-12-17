//! Local inference configuration and ownership through an OS child handle.
#![forbid(unsafe_code)]

use crate::{
    http::{Response, json_response},
    live_routes::DEFAULT_LOCAL_LLM_PORT,
    native_harness::read_loopback_health,
    storage::{self, atomic, ensure_dir_no_reparse, read},
    web_host_routes::{has_parent_dir_component, validate_regular_file_path},
};
use chrono::{DateTime, Utc};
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
    prefixes.iter().map(Path::new)
        .find(|prefix| path == prefix.join("bin/llama-server"))
        .and_then(brew_server)
}

struct Files {
    binary: Option<PathBuf>,
    model: Option<PathBuf>,
}

impl Files {
    fn resolve(root: &Path, config: &Config) -> Self {
        let binary = config.binary_path.clone()
            .or_else(|| discover(root.join("tools").join("llama-cpp"), FileKind::Binary));
        #[cfg(target_os = "macos")]
        let binary = match binary {
            Some(path) => Some(resolve_brew_link(&path, &BREW_PREFIXES).unwrap_or(path)),
            None => BREW_PREFIXES.into_iter().find_map(|p| brew_server(Path::new(p))),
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
}

#[derive(Default)]
pub(crate) struct LocalLlm {
    state: Mutex<State>,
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

impl LocalLlm {
    pub(crate) fn respond(&self, action: Action, root: &Path, body: &[u8]) -> Response {
        match self.handle(action, root, body) {
            Ok(status) => json_response(200, &status),
            Err(ApiError(status, code, message)) => {
                json_response(status, &json!({"error": code, "message": message}))
            }
        }
    }

    fn handle(&self, action: Action, root: &Path, body: &[u8]) -> Result<Value, ApiError> {
        if action != Action::Config && !body.is_empty() {
            return Err(ApiError(
                400,
                "unexpected_body",
                "This action takes no request body.",
            ));
        }
        let mut state = self.state.try_lock().map_err(|_| {
            ApiError(
                503,
                "local_llm_busy",
                "Another Local LLM request is in progress. Try again.",
            )
        })?;
        let child_status = state.refresh_child();
        if child_status.is_err() && action != Action::Status {
            return Err(ApiError(
                503,
                "process_unverified",
                "Orbis could not check the managed process. Try again.",
            ));
        }
        let config_path = root.join(CONFIG_FILE);
        if action == Action::Config {
            if state.managed.is_some() {
                return Err(ApiError(
                    409,
                    "managed_process_active",
                    "Stop the managed Local LLM before saving changes.",
                ));
            }
            if body.len() > MAX_CONFIG_BYTES {
                return Err(ApiError(
                    413,
                    "payload_too_large",
                    "The Local LLM configuration is too large.",
                ));
            }
            let config = parse_config(body)
                .map_err(|message| ApiError(400, "invalid_local_llm_config", message))?;
            for (path, kind) in [
                (config.binary_path.as_deref(), FileKind::Binary),
                (config.model_path.as_deref(), FileKind::Model),
                (config.dflash2.as_ref().and_then(|s| s.draft_model_path.as_deref()), FileKind::Model),
            ] {
                // Keep the stable Homebrew link in the saved config. Resolve
                // and revalidate it again at launch after formula upgrades.
                #[cfg(target_os = "macos")]
                if matches!(kind, FileKind::Binary)
                    && path.is_some_and(|p| resolve_brew_link(p, &BREW_PREFIXES).is_some())
                {
                    continue;
                }
                if path.is_some_and(|path| !kind.valid_path(path)) {
                    return Err(ApiError(400, "invalid_local_llm_config", kind.path_error()));
                }
            }
            let encoded = serde_json::to_vec(&config).map_err(|_| {
                ApiError(
                    500,
                    "config_encode_failed",
                    "Could not encode the Local LLM configuration.",
                )
            })?;
            if encoded.len() > MAX_CONFIG_BYTES {
                return Err(ApiError(
                    413,
                    "payload_too_large",
                    "The Local LLM configuration is too large.",
                ));
            }
            ensure_dir_no_reparse(root)
                .and_then(|()| atomic(&config_path, &encoded, None))
                .map_err(|_| {
                    ApiError(503, "config_write_failed", "Could not save local-llm.json.")
                })?;
            state.unexpected_exit = false;
            return Ok(status(root, &state, config, None, false));
        }

        // Keep the saved launch endpoint and child handle usable if the configuration
        // was edited or removed by another program while this child was running.
        let stopped_endpoint = if action == Action::Stop && state.managed.is_some() {
            Some(stop_managed(&mut state)?)
        } else {
            None
        };
        let config = match load_config(&config_path) {
            Ok(config) => config,
            Err(message) if action == Action::Status || stopped_endpoint.is_some() => {
                return Ok(unknown_config(&state, message));
            }
            Err(message) => return Err(ApiError(409, "invalid_local_llm_config", message)),
        };
        let endpoint = Endpoint::from_config(&config);
        let probe = if stopped_endpoint == Some(endpoint) {
            Probe::Closed
        } else {
            endpoint.probe()
        };
        match action {
            Action::Start => start(root, &mut state, config, endpoint, probe),
            Action::Stop if probe != Probe::Closed && stopped_endpoint.is_none() => {
                Err(unmanaged_port_error(probe))
            }
            _ => Ok(status(
                root,
                &state,
                config,
                Some(probe),
                child_status.is_err(),
            )),
        }
    }
}

fn parse_config(bytes: &[u8]) -> Result<Config, &'static str> {
    let config: Config = serde_json::from_slice(bytes)
        .map_err(|_| "Use a JSON object with valid Local LLM configuration fields.")?;
    config.validate()?;
    Ok(config)
}

fn load_config(path: &Path) -> Result<Config, &'static str> {
    match read(path, MAX_CONFIG_BYTES) {
        Ok(bytes) => parse_config(&bytes).map_err(
            |_| "local-llm.json is invalid. Open Configuration and save corrected values.",
        ),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Config::default()),
        Err(_) => Err("Could not read local-llm.json. Check its location, permissions, and size."),
    }
}

fn status(
    root: &Path,
    state: &State,
    config: Config,
    probe: Option<Probe>,
    child_unverified: bool,
) -> Value {
    let endpoint = Endpoint::from_config(&config);
    let probe = probe.unwrap_or_else(|| endpoint.probe());
    let managed = state.managed.as_ref();
    let (status, message) = if child_unverified {
        ("unknown", Some("Could not check the managed process."))
    } else if managed.is_some_and(|process| process.endpoint != endpoint) {
        (
            "unknown",
            Some(
                "The saved endpoint changed while the server was running. Stop the managed server before restarting.",
            ),
        )
    } else {
        match (probe, managed.is_some()) {
            (Probe::Healthy, _) => ("running", None),
            (Probe::Closed | Probe::Loading, true) => ("starting", None),
            (Probe::Closed, false) => (
                "stopped",
                state.unexpected_exit.then_some("The local server exited with an error. Check the selected runtime and model before retrying."),
            ),
            (Probe::Loading, false) => ("unknown", Some("A server started outside Orbis is loading a model.")),
            (Probe::Unverified, _) => ("unknown", Some("Could not verify local server health on the configured port.")),
        }
    };
    let selected = colibri::profile(root, &config);
    let (files, binary_configured, model_configured) = match &selected {
        Ok(Some(profile)) => (profile.files(), true, true),
        Ok(None) => {
            let files = Files::resolve(root, &config);
            let binary = files
                .binary
                .as_deref()
                .is_some_and(|p| FileKind::Binary.valid_path(p));
            let model = files
                .model
                .as_deref()
                .is_some_and(|p| FileKind::Model.valid_path(p));
            (files, binary, model)
        }
        Err(_) => (
            Files {
                binary: None,
                model: None,
            },
            false,
            false,
        ),
    };
    let stopped = status == "stopped";
    let message = if stopped && let Err(ApiError(_, _, reason)) = &selected {
        Some(*reason)
    } else {
        message
    };
    let runtime = managed
        .map(|process| process.runtime)
        .or_else(|| (stopped && matches!(selected, Ok(Some(_)))).then_some(colibri::RUNTIME));
    // A launch setting cannot identify a server started outside Orbis.
    let model_name = match managed {
        Some(process) => Some(process.model_name.as_str()),
        None if !stopped => None,
        None if runtime == Some(colibri::RUNTIME) => Some(colibri::MODEL),
        None => config
            .alias
            .as_deref()
            .or_else(|| files.model.as_deref()?.file_stem()?.to_str()),
    };
    json!({
        "status": status,
        "external": managed.is_none() && matches!(probe, Probe::Healthy | Probe::Loading),
        "message": message,
        "managed_pid": managed.map(|process| process.pid),
        "started_at": managed.map(|process| process.started_at),
        "port": config.port,
        "model_name": model_name,
        "runtime": runtime,
        "model_label": (runtime == Some(colibri::RUNTIME)).then_some("Qwen4 35B A3B · Colibri"),
        "can_start": stopped && selected.is_ok(),
        "binary_configured": binary_configured,
        "model_configured": model_configured,
        "resolved_binary_path": files.binary,
        "resolved_model_path": files.model,
        "config": config,
    })
}

fn unknown_config(state: &State, message: &'static str) -> Value {
    let managed = state.managed.as_ref();
    json!({
        "status": "unknown",
        "message": message,
        "managed_pid": managed.map(|process| process.pid),
        "started_at": managed.map(|process| process.started_at),
        "port": managed.map(|process| process.endpoint.address.port()),
        "model_name": managed.map(|process| process.model_name.as_str()),
        "binary_configured": null,
        "model_configured": null,
        "config": null,
    })
}

fn unmanaged_port_error(probe: Probe) -> ApiError {
    let message = if probe == Probe::Unverified {
        "Orbis could not verify the port is free. Check what is using it or choose a different port."
    } else {
        "This server was started outside Orbis. Stop it from its original launcher or choose a different port."
    };
    ApiError(409, "port_not_verified_free", message)
}

fn start(
    root: &Path,
    state: &mut State,
    config: Config,
    endpoint: Endpoint,
    probe: Probe,
) -> Result<Value, ApiError> {
    if let Some(managed) = &state.managed
        && managed.endpoint != endpoint
    {
        return Err(ApiError(
            409,
            "managed_process_active",
            "Stop the managed Local LLM before starting on another port.",
        ));
    }
    let already_running = probe == Probe::Healthy;
    if !already_running && state.managed.is_none() {
        if probe != Probe::Closed {
            return Err(unmanaged_port_error(probe));
        }
        let (mut command, runtime, model_name) = match colibri::profile(root, &config)? {
            Some(profile) => (
                profile.command()?,
                colibri::RUNTIME,
                colibri::MODEL.to_owned(),
            ),
            None => llama_launch(root, &config, endpoint)?,
        };
        let mut child = ChildGuard::spawn_in_tree(&mut command).map_err(|_| {
            ApiError(
                503,
                "launch_failed",
                "Could not start the configured local server.",
            )
        })?;
        state.managed = Some(Managed {
            pid: child.child_mut().id(),
            child,
            endpoint,
            started_at: Utc::now(),
            model_name,
            runtime,
        });
        state.unexpected_exit = false;
    }
    let mut result = status(root, state, config, Some(probe), false);
    result["already_running"] = json!(already_running);
    Ok(result)
}

fn llama_launch(
    root: &Path,
    config: &Config,
    endpoint: Endpoint,
) -> Result<(Command, &'static str, String), ApiError> {
    let files = Files::resolve(root, config);
    let binary = files
        .binary
        .as_deref()
        .filter(|path| FileKind::Binary.valid_path(path))
        .ok_or(ApiError(
            409,
            "binary_missing",
            FileKind::Binary.path_error(),
        ))?;
    let model = files
        .model
        .as_deref()
        .filter(|path| FileKind::Model.valid_path(path))
        .ok_or(ApiError(409, "model_missing", FileKind::Model.path_error()))?;
    let mut command = build_command(binary, model, config, endpoint);
    dflash2::configure(&mut command, config, || dflash2::probe(binary))?;
    let name = config.alias.clone().unwrap_or_else(|| {
        model
            .file_stem()
            .unwrap_or(model.as_os_str())
            .to_string_lossy()
            .into_owned()
    });
    Ok((command, "llama.cpp", name))
}

fn build_command(binary: &Path, model: &Path, config: &Config, endpoint: Endpoint) -> Command {
    let mut command = server_command(binary);
    command
        .arg("--model")
        .arg(model)
        .arg("--host")
        .arg(endpoint.address.ip().to_string())
        .arg("--port")
        .arg(endpoint.address.port().to_string())
        .args(&config.extra_args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(alias) = &config.alias {
        command.arg("--alias").arg(alias);
    }
    command
}

// The capability probe and managed launch must see the same sanitized environment.
fn server_command(binary: &Path) -> Command {
    let mut command = Command::new(binary);
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("LLAMA_ARG_")
        {
            command.env_remove(key);
        }
    }
    command
}

fn stop_managed(state: &mut State) -> Result<Endpoint, ApiError> {
    let managed = state.managed.as_mut().expect("managed child checked");
    let endpoint = managed.endpoint;
    let deadline = Instant::now() + Duration::from_millis(LOCAL_LLM_STOP_TIMEOUT_MS);
    let stop_error = || {
        ApiError(
            503,
            "stop_failed",
            "Could not stop the managed local server. Try again.",
        )
    };
    managed.child.terminate_tree();
    while Instant::now() < deadline {
        if let Some(process) = &mut state.managed
            && process
                .child
                .try_wait_exited()
                .map_err(|_| stop_error())?
                .is_some()
        {
            state.managed = None;
            state.unexpected_exit = false;
        }
        if state.managed.is_none()
            && matches!(
                endpoint.connect(
                    deadline
                        .min(Instant::now() + Duration::from_millis(LOCAL_LLM_HEALTH_TIMEOUT_MS))
                ),
                Ok(None)
            )
        {
            return Ok(endpoint);
        }
        thread::sleep(
            deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(STOP_POLL_INTERVAL_MS)),
        );
    }
    Err(ApiError(
        503,
        "stop_unverified",
        "Could not confirm the process exited and released its port. Check the port before starting again.",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::temp_root;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
    };

    fn for_listener(listener: &TcpListener) -> Config {
        Config {
            port: listener.local_addr().unwrap().port(),
            ..Config::default()
        }
    }

    fn send_health(listener: &TcpListener, status: &str, body: &str) {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_millis(LOCAL_LLM_HEALTH_TIMEOUT_MS)))
            .unwrap();
        let mut reader = BufReader::new(&stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert_eq!(line, "GET /health HTTP/1.1\r\n");
        while line != "\r\n" {
            line.clear();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
        }
        write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    }

    #[test]
    fn rejects_unsafe_or_ambiguous_config() {
        let invalid: &[&[u8]] = &[
            br#"{"host":"0.0.0.0"}"#,
            br#"{"host":"127.0.0.1.invalid"}"#,
            br#"{"port":0}"#,
            br#"{"port":65536}"#,
            br#"{"port":8020,"port":8021}"#,
            br#"{"unknown":true}"#,
            br#"{"binary_path":"llama-server"}"#,
            br#"{"model_path":"../weights.gguf"}"#,
            br#"{"extra_args":["--host","0.0.0.0"]}"#,
            br#"{"extra_args":["--port=8080"]}"#,
            br#"{"extra_args":["--config","config.json"]}"#,
            br#"{"extra_args":["-m","other.gguf"]}"#,
            br#"{"extra_args":["-ngl","--host","0.0.0.0"]}"#,
            br#"{"extra_args":["--temp","1;echo"]}"#,
            br#"{"extra_args":["--temp","1\u0000"]}"#,
        ];
        for input in invalid {
            assert!(parse_config(input).is_err(), "accepted {input:?}");
        }
        for host in ["127.0.0.1", "localhost", "::1"] {
            let config = parse_config(
                &serde_json::to_vec(&json!({
                    "host": host,
                    "alias": "custom model",
                    "extra_args": ["-ngl", "-1", "--parallel", "2"],
                }))
                .unwrap(),
            )
            .unwrap();
            let command = build_command(
                Path::new("fixture-llama-server"),
                Path::new("model path/model.gguf"),
                &config,
                Endpoint::from_config(&config),
            );
            assert_eq!(command.get_program(), "fixture-llama-server");
            assert_eq!(
                command
                    .get_args()
                    .map(|arg| arg.to_str().unwrap())
                    .collect::<Vec<_>>(),
                [
                    "--model",
                    "model path/model.gguf",
                    "--host",
                    if host == "localhost" {
                        "127.0.0.1"
                    } else {
                        host
                    },
                    "--port",
                    "8096",
                    "-ngl",
                    "-1",
                    "--parallel",
                    "2",
                    "--alias",
                    "custom model",
                ],
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_brew_server_requires_an_executable_in_the_formula_cellar() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let root = temp_root("fw-macos-brew");
        let bin = root.join("bin/llama-server");
        let formula = root.join("Cellar/llama.cpp/123/bin/llama-server");
        fs::create_dir_all(bin.parent().unwrap()).unwrap();
        fs::create_dir_all(formula.parent().unwrap()).unwrap();
        fs::write(&formula, "").unwrap();
        symlink(&formula, &bin).unwrap();
        assert_eq!(brew_server(&root), None);
        fs::set_permissions(&formula, fs::Permissions::from_mode(0o755)).unwrap();
        let prefixes = [root.to_str().unwrap()];
        assert_eq!(resolve_brew_link(&bin, &prefixes), Some(formula));
        assert_eq!(resolve_brew_link(&bin, &["/unrelated"]), None);
        fs::remove_file(&bin).unwrap();
        symlink("/bin/sh", &bin).unwrap();
        assert_eq!(brew_server(&root), None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn config_creation_edit_and_discovery_round_trip() {
        let root = temp_root("fw-local-llm-config");
        let models = root.join("models").join("nested");
        fs::create_dir_all(&models).unwrap();
        let model = models.join("a-00001-of-00002.gguf");
        fs::write(&model, "").unwrap();
        fs::write(models.join("A-00002-of-00002.gguf"), "").unwrap();
        let bin_dir = root.join("tools").join("llama-cpp").join("build");
        fs::create_dir_all(&bin_dir).unwrap();
        let binary = bin_dir.join(if cfg!(windows) {
            "llama-server.exe"
        } else {
            "llama-server"
        });
        fs::write(&binary, "").unwrap();
        let config = Config::default();
        let files = Files::resolve(&root, &config);
        assert_eq!(files.model, Some(model.clone()));
        assert_eq!(files.binary, Some(binary.clone()));
        assert!(
            !FileKind::Model.valid_path(
                &models
                    .join("..")
                    .join("nested")
                    .join(model.file_name().unwrap())
            )
        );

        let port_guard = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let llm = LocalLlm::default();
        let mut custom = for_listener(&port_guard);
        drop(port_guard);
        custom.binary_path = Some(binary);
        custom.model_path = Some(model);
        custom.alias = Some("custom".into());
        let config_file = root.join(CONFIG_FILE);
        for alias in ["custom", "edited"] {
            custom.alias = Some(alias.into());
            let response = llm
                .handle(Action::Config, &root, &serde_json::to_vec(&custom).unwrap())
                .unwrap();
            assert_eq!(response["config"]["alias"], alias);
            assert_eq!(response["binary_configured"], true);
            assert_eq!(response["model_configured"], true);
            assert_eq!(load_config(&config_file).unwrap(), custom);
        }
        let mut invalid = custom.clone();
        invalid.model_path = Some(models.join("missing.gguf"));
        assert_eq!(
            llm.respond(
                Action::Config,
                &root,
                &serde_json::to_vec(&invalid).unwrap()
            )
            .status,
            400
        );
        assert_eq!(load_config(&config_file).unwrap(), custom);
        fs::write(&config_file, vec![b' '; MAX_CONFIG_BYTES + 1]).unwrap();
        let response = llm.handle(Action::Status, &root, b"").unwrap();
        assert_eq!(response["status"], "unknown");
        assert!(response["port"].is_null());
        assert!(response["config"].is_null());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn external_healthy_start_is_idempotent_and_stop_keeps_listener() {
        let root = temp_root("fw-local-llm-external");
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let config = for_listener(&listener);
        fs::write(root.join(CONFIG_FILE), serde_json::to_vec(&config).unwrap()).unwrap();
        let fixture = thread::spawn(move || {
            for _ in 0..3 {
                send_health(&listener, "200 OK", r#"{"status":"ok"}"#);
            }
        });
        let llm = LocalLlm::default();
        let response = llm.handle(Action::Start, &root, b"").unwrap();
        assert_eq!(response["already_running"], true);
        assert_eq!(response["external"], true);
        assert_eq!(response["status"], "running");
        assert!(response["managed_pid"].is_null());
        assert!(response["model_name"].is_null());
        let error = llm.handle(Action::Stop, &root, b"").unwrap_err();
        assert_eq!(error.0, 409);
        assert!(error.2.contains("original launcher"));
        assert_eq!(
            llm.handle(Action::Status, &root, b"").unwrap()["status"],
            "running"
        );
        fixture.join().unwrap();
        // Another test can claim the port as soon as the fixture drops its listener.
        let state = llm.state.lock().unwrap();
        assert_eq!(
            status(&root, &state, config, Some(Probe::Closed), false)["status"],
            "stopped"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn health_rejects_unverified_and_distinguishes_loading() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let endpoint = Endpoint::from_config(&for_listener(&listener));
        let fixture = thread::spawn(move || {
            send_health(&listener, "200 OK", r#"{"ready":true}"#);
            send_health(
                &listener,
                "503 Service Unavailable",
                r#"{"error":{"type":"unavailable_error","message":"Loading model"}}"#,
            );
        });
        assert_eq!(endpoint.probe(), Probe::Unverified);
        assert_eq!(endpoint.probe(), Probe::Loading);
        fixture.join().unwrap();
    }

    // The child gets its own executable instance and can outlive a failed test
    // until this watchdog exits. Ordinary test discovery exits immediately.
    #[test]
    fn local_llm_toggle_requires_ownership_to_stop() {
        let html = fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../web/index.html"
        ))
        .unwrap();
        let (_, controls) = html
            .split_once("function initLocalLlmControls() {")
            .unwrap();
        let (render, _) = controls.split_once("async function request(").unwrap();
        let script = [
            r#"const assert = require("node:assert/strict");
               const $ = () => ({querySelector: () => ({}), closest: () => ({open:false})});"#,
            render,
            r#"bearer = "fixture";
               for (const status of ["running", "starting", "unknown"]) {
                 snapshot = { status, managed_pid: null, external: status === "unknown" };
                 render();
                 assert.equal(toggle.textContent, "Stop");
                 assert.equal(toggle.disabled, true);
                 assert.match(toggle.title, /outside Orbis/);
               }
               snapshot = {status:"running", managed_pid:123};
               render();
               assert.equal(toggle.textContent, "Stop");
               assert.equal(toggle.disabled, false);
               assert.equal(toggle.title, "");
               snapshot = {status:"stopped", managed_pid:null};
               render();
               assert.equal(toggle.textContent, "Start");
               assert.equal(toggle.disabled, false);"#,
        ]
        .join("\n");
        let mut node = Command::new("node");
        node.args(["-e", &script]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            node.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
        }
        assert!(node.status().expect("Node.js for UI test").success());
    }

    #[test]
    fn managed_child_fixture() {
        if let Some(marker) = std::env::var_os("ORBIS_TEST_LOCAL_LLM_READY") {
            let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let pending = Path::new(&marker).with_extension("pending");
            fs::write(&pending, socket.local_addr().unwrap().to_string()).unwrap();
            fs::rename(pending, marker).unwrap();
            thread::sleep(Duration::from_secs(15));
        }
    }

    fn managed_fixture(root: &Path) -> (LocalLlm, u32) {
        let port_guard = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let config = for_listener(&port_guard);
        drop(port_guard);
        fs::write(root.join(CONFIG_FILE), serde_json::to_vec(&config).unwrap()).unwrap();
        let marker = root.join("ready");
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", "local_llm::tests::managed_child_fixture"])
            .env("ORBIS_TEST_LOCAL_LLM_READY", &marker)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = ChildGuard::spawn_in_tree(&mut command).unwrap();
        let pid = child.child_mut().id();
        let llm = LocalLlm::default();
        llm.state.lock().unwrap().managed = Some(Managed {
            child,
            pid,
            endpoint: Endpoint::from_config(&config),
            started_at: Utc::now(),
            model_name: "synthetic".into(),
            runtime: "llama.cpp",
        });
        let deadline = Instant::now() + Duration::from_millis(LOCAL_LLM_STOP_TIMEOUT_MS);
        while !marker.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(STOP_POLL_INTERVAL_MS));
        }
        assert!(marker.exists());
        (llm, pid)
    }

    #[test]
    fn dropping_service_releases_managed_child_socket() {
        let root = temp_root("fw-local-llm-drop");
        let (llm, _) = managed_fixture(&root);
        let address: SocketAddr = fs::read_to_string(root.join("ready"))
            .unwrap()
            .parse()
            .unwrap();
        assert!(TcpListener::bind(address).is_err());
        drop(llm);
        TcpListener::bind(address).expect("child socket released on drop");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stop_reaps_only_owned_child_and_confirms_port_release() {
        let root = temp_root("fw-local-llm-managed");
        let (llm, pid) = managed_fixture(&root);
        let status = llm.handle(Action::Status, &root, b"").unwrap();
        let stopped = llm.handle(Action::Stop, &root, b"").unwrap();
        assert_eq!(status["status"], "starting");
        assert_eq!(status["managed_pid"], pid);
        assert_eq!(stopped["status"], "stopped");
        assert!(stopped["managed_pid"].is_null());
        fs::remove_dir_all(root).unwrap();
    }
}
