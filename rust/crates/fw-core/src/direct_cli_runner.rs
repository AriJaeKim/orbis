//! Single-turn provider requests for standalone scheduled jobs and chat.
//!
//! The executor owns the spec until the child exits. It must write and close
//! piped stdin, enforce the wall-clock timeout, bound stdout/stderr, and check
//! the exit code (or HTTP status) before parsing a reply.
#![forbid(unsafe_code)]

use crate::json::{Limits, parse_strict};
use std::{
    env,
    ffi::{OsStr, OsString},
    fmt::Write as _,
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Provider {
    Claude,
    Codex,
    Agy,
    Bonsai,
}

pub const CLI_TIMEOUT: Duration = Duration::from_secs(300);
mod bonsai;
mod catalog_efforts;
mod efforts;
pub use bonsai::DEFAULT_BONSAI_BASE_URL;
pub use efforts::{
    MAX_EFFORT_SLUG_BYTES, agy_effort, validate_agy_model, effort_allowed_with_catalog, is_valid_effort_slug,
    validate_model_and_effort_with_catalog,
};
pub const BONSAI_TIMEOUT: Duration = Duration::from_secs(75);
pub const MAX_MODEL_BYTES: usize = 256;
pub const MAX_PROMPT_BYTES: usize = 128 * 1024;
pub const MAX_SESSION_ID_BYTES: usize = 256;

/// Environment variable controlling Claude Code deferred tool search.
pub const CLAUDE_ENABLE_TOOL_SEARCH_ENV: &str = "ENABLE_TOOL_SEARCH";
/// Default value for `ENABLE_TOOL_SEARCH` on Claude invocations so 1M-context
/// sessions avoid `auto` cache-write spikes when late MCP servers connect.
pub const CLAUDE_ENABLE_TOOL_SEARCH_DEFAULT: &str = "true";
pub const CLAUDE_MAX_MCP_OUTPUT_TOKENS_ENV: &str = "MAX_MCP_OUTPUT_TOKENS";
pub const CLAUDE_MAX_MCP_OUTPUT_TOKENS_DEFAULT: &str = "12000";
pub const CLAUDE_DEFAULTS: [(&str, &str); 2] = [
    (CLAUDE_ENABLE_TOOL_SEARCH_ENV, CLAUDE_ENABLE_TOOL_SEARCH_DEFAULT),
    (CLAUDE_MAX_MCP_OUTPUT_TOKENS_ENV, CLAUDE_MAX_MCP_OUTPUT_TOKENS_DEFAULT),
];
/// Non-empty fallback prompt supplied when resuming/continuing a Claude session
/// with a blank or missing prompt so prefill errors do not silently disable tool search.
pub const DEFAULT_CLAUDE_RESUME_PROMPT: &str = "Continue from where you left off.";

/// Resolve the `ENABLE_TOOL_SEARCH` environment value for a Claude CLI invocation.
/// Preserves a caller's explicit non-blank override; otherwise defaults to
/// [`CLAUDE_ENABLE_TOOL_SEARCH_DEFAULT`] (`"true"`).
pub fn resolve_claude_tool_search_env(explicit_override: Option<&OsStr>) -> OsString {
    claude_env_value(explicit_override, CLAUDE_ENABLE_TOOL_SEARCH_DEFAULT)
}

pub fn claude_env_value(explicit_override: Option<&OsStr>, default: &str) -> OsString {
    match explicit_override {
        Some(value) if !value.to_string_lossy().trim().is_empty() => value.to_os_string(),
        _ => OsString::from(default),
    }
}

/// Returns `true` when `args` invoke Claude CLI session resume or continue
/// (`--resume`, `-r`, `--resume=...`, `--continue`, `-c`), stopping at `--`.
pub fn is_claude_resume_args<S: AsRef<str>>(args: &[S]) -> bool {
    for raw in args {
        let arg = raw.as_ref();
        if arg == "--" {
            break;
        }
        if matches!(arg, "--resume" | "-r" | "--continue" | "-c") || arg.starts_with("--resume=") {
            return true;
        }
    }
    false
}

/// Ensure a Claude resume/continue invocation always carries a non-empty prompt.
/// Blank or missing prompts fall back to [`DEFAULT_CLAUDE_RESUME_PROMPT`].
pub fn ensure_claude_resume_prompt(prompt: Option<&str>) -> String {
    match prompt {
        Some(text) if !text.trim().is_empty() => text.to_owned(),
        _ => DEFAULT_CLAUDE_RESUME_PROMPT.to_owned(),
    }
}

/// Fresh, private working directory owned by one invocation.
pub struct RunDirectory(PathBuf);

impl RunDirectory {
    fn create() -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = env::temp_dir().canonicalize()?;
        let builder = fs::DirBuilder::new();
        #[cfg(unix)]
        let builder = {
            use std::os::unix::fs::DirBuilderExt;
            let mut private = builder;
            private.mode(0o700);
            private
        };
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = root.join(format!("fw-direct-{}-{id}", std::process::id()));
            match builder.create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for RunDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub enum DirectRequest {
    Cli {
        command: Box<Command>,
        stdin_prompt: Option<String>,
        directory: RunDirectory,
        timeout: Duration,
    },
    /// POST the UTF-8 body as application/json without credentials or redirects.
    Http {
        url: String,
        body: String,
        timeout: Duration,
    },
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn json_string(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0'..='\u{1f}' => write!(out, "\\u{:04x}", u32::from(c)).unwrap(),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

pub const CARBON_EFFORTS: [&str; 3] = ["low", "medium", "high"];
pub const CARBON_DEFAULT: &str = "high";
pub const HELIUM_EFFORTS: [&str; 4] = ["low", "medium", "high", "xhigh"];

fn split_effort_suffix(id: &str) -> (&str, Option<&'static str>) {
    id.rsplit_once('-')
        .and_then(|(base, level)| {
            EFFORTS
                .iter()
                .copied()
                .find(|e| level.eq_ignore_ascii_case(e))
                .map(|canonical| (base, Some(canonical)))
        })
        .unwrap_or((id, None))
}

fn carbon_parts(model: &str) -> (&str, Option<&'static str>) {
    let tail = model.trim().rsplit('/').next().unwrap_or_default();
    split_effort_suffix(tail.split(':').next().unwrap_or_default())
}

pub fn is_helium(model: &str) -> bool {
    carbon_parts(model).0.eq_ignore_ascii_case("gemini-helium")
}

pub fn is_carbon(model: &str) -> bool {
    carbon_parts(model).0.eq_ignore_ascii_case("gemini-4-carbon")
}

const EFFORTS: [&str; 8] = [
    "low",
    "medium",
    "high",
    "xhigh",
    "max",
    "ultra",
    "persistent",
    "ultrathink",
];

const CLAUDE_ENV_KEYS: &[&str] = &[
    CLAUDE_MAX_MCP_OUTPUT_TOKENS_ENV,
    "CLAUDE_CONFIG_DIR",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "ANTHROPIC_API_KEY",
];

const BASELINE_ENV_KEYS: &[&str] = &[
    "HOME",
    "USERPROFILE",
    "SYSTEMROOT",
    "WINDIR",
    "APPDATA",
    "LOCALAPPDATA",
    "TMP",
    "TEMP",
    "TMPDIR",
    "LANG",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];

#[cfg(test)]
fn validate_model_and_effort(model: &str, effort: Option<&str>) -> io::Result<()> {
    efforts::validate_model_and_effort_with_catalog(model, effort, &[])
}

fn prepare_cli_command(
    program: &str,
    provider_env: &[&str],
    env_lookup: &impl Fn(&str) -> Option<OsString>,
) -> io::Result<Command> {
    #[cfg(windows)]
    let program = format!("{program}.exe");
    let mut command = Command::new(program);
    command.env_clear();
    for &key in BASELINE_ENV_KEYS.iter().chain(provider_env) {
        let explicit = env_lookup(key);
        let value = match key {
            CLAUDE_MAX_MCP_OUTPUT_TOKENS_ENV => Some(claude_env_value(
                explicit.as_deref(), CLAUDE_MAX_MCP_OUTPUT_TOKENS_DEFAULT,
            )),
            _ => explicit,
        };
        if let Some(value) = value {
            command.env(key, value);
        }
    }
    if let Some(path) = env_lookup("PATH") {
        let path = env::join_paths(env::split_paths(&path).filter(|p| p.is_absolute()))
            .map_err(|_| invalid("invalid executable search path"))?;
        command.env("PATH", path);
    }
    Ok(command)
}

fn finalize_cli_request(
    mut command: Command,
    stdin_prompt: Option<String>,
) -> io::Result<DirectRequest> {
    let directory = RunDirectory::create()?;
    command
        .current_dir(directory.path())
        .stdin(if stdin_prompt.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    Ok(DirectRequest::Cli {
        command: Box::new(command),
        stdin_prompt,
        directory,
        timeout: CLI_TIMEOUT,
    })
}

/// Build a headless invocation. Explicit effort overrides an agy model suffix.
/// CLI programs resolve via the daemon's trusted executable search path.
/// On Windows the native provider .exe must be installed on that path.
pub fn build_request(
    provider: Provider,
    model: &str,
    effort: Option<&str>,
    prompt: &str,
) -> io::Result<DirectRequest> {
    build_request_with_env(provider, model, effort, prompt, |key| env::var_os(key))
}

/// Build a headless invocation admitting live catalog-reported effort slugs
/// while enforcing explicit legacy model caps and strict slug validation.
pub fn build_request_with_catalog(
    provider: Provider,
    model: &str,
    effort: Option<&str>,
    catalog_efforts: &[String],
    prompt: &str,
) -> io::Result<DirectRequest> {
    build_authorized_request(provider, model, effort, catalog_efforts, prompt, None)
}

/// Authorization must come from trusted policy evidence, never from provider catalog data.
pub fn build_authorized_request(
    provider: Provider,
    model: &str,
    effort: Option<&str>,
    catalog_efforts: &[String],
    prompt: &str,
    authorization: Option<crate::quant_risk::EffortAuthorization<'_>>,
) -> io::Result<DirectRequest> {
    build_request_with_env_and_catalog(
        provider, model, effort, catalog_efforts, prompt, authorization, |key| env::var_os(key),
    )
}

fn worker_prompt(provider: Provider, prompt: &str, effort: Option<&str>) -> String {
    use crate::family_adapter::{Effort, ModelFamily, WorkerPacket};
    let family = match provider {
        Provider::Claude => ModelFamily::Anthropic,
        Provider::Codex => ModelFamily::OpenAi,
        Provider::Agy => ModelFamily::Gemini,
        Provider::Bonsai => unreachable!(),
    };
    let packet = WorkerPacket {
        task: prompt,
        invariants: "Read only. Do not change files.",
        ..Default::default()
    };
    family.render(&packet, effort.and_then(Effort::parse), "plan").prompt
}

fn build_request_with_env(
    provider: Provider,
    model: &str,
    effort: Option<&str>,
    prompt: &str,
    env_lookup: impl Fn(&str) -> Option<OsString>,
) -> io::Result<DirectRequest> {
    let discovered =
        catalog_efforts::discover_catalog_efforts(provider, model, effort, &env_lookup);
    build_request_with_env_and_catalog(provider, model, effort, &discovered, prompt, None, env_lookup)
}

fn build_request_with_env_and_catalog(
    provider: Provider,
    model: &str,
    effort: Option<&str>,
    catalog_efforts: &[String],
    prompt: &str,
    authorization: Option<crate::quant_risk::EffortAuthorization<'_>>,
    env_lookup: impl Fn(&str) -> Option<OsString>,
) -> io::Result<DirectRequest> {
    efforts::validate_model_and_effort_with_catalog(model, effort, catalog_efforts)?;
    let (base, suffix_effort) = split_effort_suffix(model);
    let requested = if provider == Provider::Agy {
        validate_agy_model(model)?;
        effort.or(suffix_effort)
    } else {
        effort
    };
    crate::quant_risk::guard_effort(provider, model, requested, authorization)?;
    if prompt.trim().is_empty() || prompt.contains('\0') || prompt.len() > MAX_PROMPT_BYTES {
        return Err(invalid("invalid prompt"));
    }

    let (program, provider_env): (&str, &[&str]) = match provider {
        Provider::Claude => ("claude", CLAUDE_ENV_KEYS),
        Provider::Codex => ("codex", &["CODEX_HOME", "OPENAI_API_KEY"]),
        Provider::Agy => (
            "agy",
            &[
                "AGY_HOME",
                "AGY_CONFIG_DIR",
                "GEMINI_API_KEY",
                "GOOGLE_API_KEY",
                "GOOGLE_CLOUD_PROJECT",
            ],
        ),
        Provider::Bonsai => {
            let body = format!(
                r#"{{"model":{},"messages":[{{"role":"user","content":{}}}],"stream":false}}"#,
                json_string(model),
                json_string(prompt)
            );
            return Ok(DirectRequest::Http {
                url: bonsai::chat_url(env_lookup("BONSAI_BASE_URL"))?,
                body,
                timeout: BONSAI_TIMEOUT,
            });
        }
    };
    let effort = if matches!(provider, Provider::Agy) {
        agy_effort(base, requested)
    } else {
        effort
    };
    let prompt = worker_prompt(provider, prompt, effort);
    let mut command = prepare_cli_command(program, provider_env, &env_lookup)?;
    let stdin_prompt = match provider {
        Provider::Claude => {
            command.env(
                CLAUDE_ENABLE_TOOL_SEARCH_ENV,
                resolve_claude_tool_search_env(
                    env_lookup(CLAUDE_ENABLE_TOOL_SEARCH_ENV).as_deref(),
                ),
            );
            command.args([
                "-p",
                "--output-format",
                "json",
                "--permission-mode",
                "plan",
                "--tools",
                "",
                "--strict-mcp-config",
                "--no-session-persistence",
                "--model",
                model,
            ]);
            if let Some(level) = effort {
                command.args(["--effort", level]);
            }
            Some(prompt)
        }
        Provider::Codex => {
            command.args([
                "exec",
                "--json",
                "--skip-git-repo-check",
                "--ephemeral",
                "--sandbox",
                "read-only",
                "--model",
                model,
            ]);
            if let Some(level) = effort {
                command.args(["-c", &format!("model_reasoning_effort=\"{level}\"")]);
            }
            command.arg("-");
            Some(prompt)
        }
        Provider::Agy => {
            command.args([
                "--output-format",
                "json",
                "--mode",
                "plan",
                "--model",
                base,
            ]);
            if let Some(level) = effort {
                command.args(["--effort", if level == "max" { "xhigh" } else { level }]);
            }
            let args = command.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect::<Vec<_>>();
            let (print, stdin) = crate::family_adapter::agy_print(&args, prompt);
            command.arg(print);
            stdin
        }
        Provider::Bonsai => unreachable!(),
    };
    finalize_cli_request(command, stdin_prompt)
}

/// Build a headless Claude `--resume <session_id>` (or `--continue` when `session_id` is `None`)
/// request, always supplying a non-empty stdin prompt (`DEFAULT_CLAUDE_RESUME_PROMPT` when blank)
/// and defaulting `ENABLE_TOOL_SEARCH=true` unless explicitly overridden.
pub fn build_claude_resume_request(
    model: &str,
    effort: Option<&str>,
    session_id: Option<&str>,
    prompt: Option<&str>,
) -> io::Result<DirectRequest> {
    build_claude_resume_request_with_env(model, effort, session_id, prompt, |key| env::var_os(key))
}

fn build_claude_resume_request_with_env(
    model: &str,
    effort: Option<&str>,
    session_id: Option<&str>,
    prompt: Option<&str>,
    env_lookup: impl Fn(&str) -> Option<OsString>,
) -> io::Result<DirectRequest> {
    let discovered =
        catalog_efforts::discover_catalog_efforts(Provider::Claude, model, effort, &env_lookup);
    efforts::validate_model_and_effort_with_catalog(model, effort, &discovered)?;
    crate::quant_risk::guard_effort(Provider::Claude, model, effort, None)?;
    if let Some(id) = session_id
        && (id.is_empty()
            || id.len() > MAX_SESSION_ID_BYTES
            || !id.as_bytes()[0].is_ascii_alphanumeric()
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)))
    {
        return Err(invalid("invalid session identifier"));
    }
    if let Some(text) = prompt
        && (text.contains('\0') || text.len() > MAX_PROMPT_BYTES)
    {
        return Err(invalid("invalid prompt"));
    }

    let effective_prompt = ensure_claude_resume_prompt(prompt);
    let mut command = prepare_cli_command("claude", CLAUDE_ENV_KEYS, &env_lookup)?;
    command.env(
        CLAUDE_ENABLE_TOOL_SEARCH_ENV,
        resolve_claude_tool_search_env(env_lookup(CLAUDE_ENABLE_TOOL_SEARCH_ENV).as_deref()),
    );
    command.args([
        "-p",
        "--output-format",
        "json",
        "--permission-mode",
        "plan",
        "--tools",
        "",
        "--strict-mcp-config",
        "--model",
        model,
    ]);
    match session_id {
        Some(id) => command.args(["--resume", id]),
        None => command.arg("--continue"),
    };
    if let Some(level) = effort {
        command.args(["--effort", level]);
    }
    finalize_cli_request(command, Some(worker_prompt(Provider::Claude, &effective_prompt, effort)))
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct TokenUsage {
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub cache_read: Option<u64>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Reply {
    pub text: String,
    pub usage: TokenUsage,
}

/// Decode a successful CLI stdout or Bonsai response body. Codex emits JSONL.
/// Missing usage remains unknown. Error envelopes and incomplete turns fail closed.
pub fn parse_reply(provider: Provider, bytes: &[u8]) -> io::Result<Reply> {
    let bad = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid or incomplete provider reply",
        )
    };
    let limits = Limits::default();
    if bytes.len() > limits.max_bytes {
        return Err(bad());
    }
    let parse = |bytes: &[u8]| parse_strict(bytes, limits).map_err(|_| bad());
    let (text, envelope) = if provider == Provider::Codex {
        let mut text = None;
        let mut completed = None;
        for line in bytes
            .split(|&b| b == b'\n')
            .filter(|s| !s.trim_ascii().is_empty())
        {
            if completed.is_some() {
                return Err(bad());
            }
            let event = parse(line)?;
            match event["type"].as_str().ok_or_else(bad)? {
                "error" | "turn.failed" => return Err(bad()),
                "item.completed" if event["item"]["type"] == "agent_message" => {
                    text = Some(event["item"]["text"].as_str().ok_or_else(bad)?.to_owned());
                }
                "turn.completed" => completed = Some(event),
                _ => {}
            }
        }
        (text.ok_or_else(bad)?, completed.ok_or_else(bad)?)
    } else {
        let envelope = parse(bytes)?;
        let value = match provider {
            Provider::Claude
                if envelope["type"] == "result"
                    && envelope["subtype"] == "success"
                    && envelope["is_error"] != true =>
            {
                &envelope["result"]
            }
            Provider::Agy if envelope["status"] == "SUCCESS" => &envelope["response"],
            Provider::Bonsai if envelope["error"].is_null() => {
                &envelope["choices"][0]["message"]["content"]
            }
            _ => return Err(bad()),
        };
        (value.as_str().ok_or_else(bad)?.to_owned(), envelope)
    };
    if text.trim().is_empty() {
        return Err(bad());
    }
    let usage = &envelope["usage"];
    if !usage.is_null() && !usage.is_object() {
        return Err(bad());
    }
    let count = |key| {
        usage
            .pointer(key)
            .map(|v| v.as_u64().ok_or_else(bad))
            .transpose()
    };
    let (input, output, cache) = match provider {
        Provider::Claude => (
            "/input_tokens",
            "/output_tokens",
            "/cache_read_input_tokens",
        ),
        Provider::Codex => ("/input_tokens", "/output_tokens", "/cached_input_tokens"),
        Provider::Agy => ("/input_tokens", "/output_tokens", "/cache_read_tokens"),
        Provider::Bonsai => (
            "/prompt_tokens",
            "/completion_tokens",
            "/prompt_tokens_details/cached_tokens",
        ),
    };
    Ok(Reply {
        text,
        usage: TokenUsage {
            input: count(input)?,
            output: count(output)?,
            cache_read: count(cache)?,
        },
    })
}

#[cfg(test)]
mod tests;
