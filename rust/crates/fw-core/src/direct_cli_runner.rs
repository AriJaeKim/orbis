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
    MAX_EFFORT_SLUG_BYTES, agy_effort, effort_allowed_with_catalog, is_valid_effort_slug,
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
mod tests {
    use super::*;
    use std::ffi::OsStr;

    const PROMPT: &str = "--model=\"other\" & echo $HOME\n--help | %PATH% 🪴";

    fn assert_worker_packet(packet: &str, task: &str) {
        assert!(packet.starts_with("Worker only."));
        assert!(packet.contains(task));
        assert!(packet.contains("Read only."));
        assert!(packet.contains("Return a receipt"));
    }

    #[test]
    fn claude_and_codex_keep_the_prompt_on_stdin() {
        for (provider, expected) in [
            (
                Provider::Claude,
                vec![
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
                    "test",
                    "--effort",
                    "high",
                ],
            ),
            (
                Provider::Codex,
                vec![
                    "exec",
                    "--json",
                    "--skip-git-repo-check",
                    "--ephemeral",
                    "--sandbox",
                    "read-only",
                    "--model",
                    "test",
                    "-c",
                    "model_reasoning_effort=\"high\"",
                    "-",
                ],
            ),
        ] {
            let DirectRequest::Cli {
                command,
                directory,
                stdin_prompt,
                timeout,
            } = build_request(provider, "test", Some("high"), PROMPT).unwrap()
            else {
                panic!("expected CLI")
            };
            assert_eq!(command.get_args().collect::<Vec<_>>(), expected);
            let expected_program = if provider == Provider::Claude {
                "claude"
            } else {
                "codex"
            };
            assert_eq!(
                Path::new(command.get_program()).file_stem(),
                Some(OsStr::new(expected_program))
            );
            assert_worker_packet(stdin_prompt.as_deref().unwrap(), PROMPT);
            assert_eq!(command.get_current_dir(), Some(directory.path()));
            assert_eq!(timeout, CLI_TIMEOUT);
            let unrelated_key = if provider == Provider::Claude {
                "OPENAI_API_KEY"
            } else {
                "ANTHROPIC_API_KEY"
            };
            assert!(command.get_envs().all(|(key, _)| key != unrelated_key));
        }
    }

    #[test]
    fn long_agy_input_uses_print_mode_with_piped_text() {
        let prompt = "z".repeat(crate::family_adapter::MAX_AGY_ARGV_PROMPT_BYTES + 1);
        let DirectRequest::Cli { command, stdin_prompt, .. } =
            build_request(Provider::Agy, "gemini-4-neon", Some("low"), &prompt).unwrap()
        else { panic!("expected CLI") };
        assert_eq!(command.get_args().last().unwrap(), "--print");
        assert_worker_packet(stdin_prompt.as_deref().unwrap(), &prompt);
    }

    #[test]
    fn helium_thought_levels() {
        assert_eq!(agy_effort("gemini-helium", None), Some("high"));
        for level in ["low", "medium", "high", "xhigh"] {
            assert_eq!(agy_effort("gemini-helium", Some(level)), Some(level));
        }
    }

    #[test]
    fn carbon_thought_levels() {
        for (model, expected_base, expected_effort) in [
            ("gemini-4-carbon-xhigh", "gemini-4-carbon", "high"),
            ("GEMINI-4-CARBON-XHIGH", "GEMINI-4-CARBON", "high"),
            ("gemini-4-carbon-low", "gemini-4-carbon", "low"),
            ("gemini-4-carbon-medium", "gemini-4-carbon", "medium"),
        ] {
            let DirectRequest::Cli { command, .. } =
                build_request(Provider::Agy, model, None, PROMPT).unwrap()
            else {
                panic!("expected CLI")
            };
            assert_eq!(command.get_args().skip(5).take(3).collect::<Vec<_>>(),
                [expected_base, "--effort", expected_effort]);
        }
        for level in CARBON_EFFORTS {
            assert_eq!(agy_effort("gemini-4-carbon", Some(level)), Some(level));
        }
        assert_eq!(agy_effort("gemini-4-carbon", None), Some("high"));
        assert_eq!(agy_effort("gemini-4-carbon-low", None), Some("low"));
        assert_eq!(agy_effort("gemini-4-carbon-medium", None), Some("medium"));
        assert_eq!(agy_effort("GEMINI-4-CARBON-XHIGH", None), Some("high"));
        assert_eq!(agy_effort("antigravity/GEMINI-4-CARBON", Some("xhigh")), Some("high"));
        assert_eq!(agy_effort("gemini-4-carbon-xhigh", Some("xhigh")), Some("high"));
        assert_eq!(agy_effort("gemini-4-carbon-xhigh", None), Some("high"));
        assert!(is_carbon("google/GEMINI-4-CARBON-XHIGH:latest"));
        assert_eq!(agy_effort("gemini-pro-orchestrator", Some("xhigh")), Some("xhigh"));
    }

    #[test]
    fn agy_binds_prompt_and_normalizes_effort() {
        for (model, effort, expected) in [
            ("gemini-4-neon-medium", Some("max"), "xhigh"),
            ("gemini-4-neon-max", None, "xhigh"),
            ("gemini-4-neon-low", None, "low"),
            ("gemini-4-neon", Some("high"), "high"),
        ] {
            let DirectRequest::Cli {
                command,
                stdin_prompt,
                ..
            } = build_request(Provider::Agy, model, effort, PROMPT).unwrap()
            else {
                panic!("expected CLI")
            };
            assert_eq!(
                command.get_args().take(8).collect::<Vec<_>>(),
                [
                    "--output-format",
                    "json",
                    "--mode",
                    "plan",
                    "--model",
                    "gemini-4-neon",
                    "--effort",
                    expected,
                ]
            );
            let print = command.get_args().last().unwrap().to_str().unwrap();
            assert_worker_packet(print.strip_prefix("--print=").unwrap(), PROMPT);
            assert!(stdin_prompt.is_none());
        }
    }

    #[test]
    fn each_cli_owns_an_empty_working_directory() {
        let first = RunDirectory::create().unwrap();
        fs::write(first.path().join("from-first"), "test").unwrap();
        let second = RunDirectory::create().unwrap();
        assert_ne!(first.path(), second.path());
        assert_eq!(second.path().read_dir().unwrap().count(), 0);
        let old = first.path().to_path_buf();
        drop(first);
        assert!(!old.exists());
        assert!(second.path().exists());
    }

    #[test]
    fn rejects_invalid_inputs_before_building() {
        for provider in [
            Provider::Claude,
            Provider::Codex,
            Provider::Agy,
            Provider::Bonsai,
        ] {
            for model in [
                "--effort",
                "",
            ] {
                assert!(build_request(provider, model, None, "hello").is_err());
            }
            for prompt in [" ", "embedded\0nul"] {
                assert!(build_request(provider, "model", None, prompt).is_err());
            }
            assert!(build_request(provider, "model", Some("bad\"=true"), "hello").is_err());
        }
    }

    #[test]
    fn accepts_extended_effort_levels() {
        for (provider, model, effort) in [
            (Provider::Codex, "gpt-6.3-astra", "ultra"),
            (Provider::Codex, "gpt-6.3-astra", "persistent"),
            (Provider::Claude, "claude-opus-5-5", "ultrathink"),
        ] {
            let authorization = (provider == Provider::Codex)
                .then_some(crate::quant_risk::EffortAuthorization::FounderOverride);
            let DirectRequest::Cli { command, .. } =
                build_authorized_request(provider, model, Some(effort), &[], PROMPT, authorization).unwrap()
            else {
                panic!("expected CLI")
            };
            let args: Vec<_> = command
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            assert!(
                args.iter().any(|arg| arg.contains(effort)),
                "expected effort {effort} in args {args:?}"
            );
        }
    }

    #[test]
    fn parses_terminal_json_and_provider_specific_usage_fields() {
        for (provider, body) in [
            (
                Provider::Claude,
                r#"{"type":"result","subtype":"success","is_error":false,"result":"hello","usage":{"input_tokens":11,"output_tokens":2,"cache_read_input_tokens":0}}"#,
            ),
            (
                Provider::Agy,
                r#"{"status":"SUCCESS","response":"hello","usage":{"input_tokens":11,"output_tokens":2,"cache_read_tokens":0}}"#,
            ),
            (
                Provider::Bonsai,
                r#"{"choices":[{"message":{"content":"hello"}}],"usage":{"prompt_tokens":11,"completion_tokens":2,"prompt_tokens_details":{"cached_tokens":0}}}"#,
            ),
            (
                Provider::Codex,
                r#"{"type":"thread.started","thread_id":"test"}
{"type":"turn.started"}
{"type":"item.completed","item":{"type":"agent_message","text":"working"}}
{"type":"item.completed","item":{"type":"command_execution","text":"untrusted tool text"}}
{"type":"item.completed","item":{"type":"agent_message","text":"hello"}}
{"type":"turn.completed","usage":{"input_tokens":11,"output_tokens":2,"cached_input_tokens":0}}"#,
            ),
        ] {
            let reply = parse_reply(provider, body.as_bytes()).unwrap();
            assert_eq!(reply.text, "hello");
            assert_eq!(
                reply.usage,
                TokenUsage {
                    input: Some(11),
                    output: Some(2),
                    cache_read: Some(0)
                }
            );
        }
        let reply = parse_reply(
            Provider::Agy,
            br#"{"status":"SUCCESS","response":"no counters"}"#,
        )
        .unwrap();
        assert_eq!(reply.usage, TokenUsage::default());
    }

    #[test]
    fn refuses_errors_malformed_usage_and_partial_streams() {
        for (provider, body) in [
            (
                Provider::Agy,
                r#"{"status":"ERROR","response":"error detail"}"#,
            ),
            (
                Provider::Claude,
                r#"{"type":"result","subtype":"success","is_error":true,"result":"detail"}"#,
            ),
            (
                Provider::Bonsai,
                r#"{"error":{"message":"server unavailable"}}"#,
            ),
            (
                Provider::Codex,
                r#"{"type":"item.completed","item":{"type":"agent_message","text":"partial"}}"#,
            ),
            (
                Provider::Codex,
                r#"{"type":"item.completed","item":{"type":"agent_message","text":"partial"}}
{"type":"turn.failed"}"#,
            ),
            (
                Provider::Agy,
                r#"{"status":"SUCCESS","response":"ok","usage":{"input_tokens":-1}}"#,
            ),
            (
                Provider::Agy,
                r#"{"response":"old","status":"SUCCESS","response":"new"}"#,
            ),
        ] {
            assert_eq!(
                parse_reply(provider, body.as_bytes()).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }

    fn command_env(command: &Command, key: &str) -> Option<OsString> {
        command
            .get_envs()
            .find_map(|(k, v)| (k == OsStr::new(key)).then(|| v.map(OsStr::to_os_string))?)
    }

    #[test]
    fn claude_mcp_output_limit_defaults_and_overrides() {
        let key = CLAUDE_MAX_MCP_OUTPUT_TOKENS_ENV;
        for (value, expected) in [("", "12000"), ("   ", "12000"), ("4000", "4000")] {
            let request = build_request_with_env(Provider::Claude, "claude-opus-4-6", None,
                "hello", |k| (k == key).then(|| OsString::from(value))).unwrap();
            let DirectRequest::Cli { command, .. } = request else { panic!("expected CLI") };
            assert_eq!(command_env(&command, key), Some(OsString::from(expected)));
        }
    }

    #[test]
    fn claude_sets_enable_tool_search_true_by_default_and_honors_override() {
        let DirectRequest::Cli { command, .. } =
            build_request_with_env(Provider::Claude, "claude-opus-4-6", None, "hello", |_| None)
                .unwrap()
        else {
            panic!("expected CLI")
        };
        assert_eq!(
            command_env(&command, CLAUDE_ENABLE_TOOL_SEARCH_ENV),
            Some(OsString::from(CLAUDE_ENABLE_TOOL_SEARCH_DEFAULT))
        );

        // Blank override falls back to true.
        let DirectRequest::Cli { command, .. } =
            build_request_with_env(Provider::Claude, "claude-opus-4-6", None, "hello", |key| {
                (key == CLAUDE_ENABLE_TOOL_SEARCH_ENV).then(|| OsString::from("   "))
            })
            .unwrap()
        else {
            panic!("expected CLI")
        };
        assert_eq!(
            command_env(&command, CLAUDE_ENABLE_TOOL_SEARCH_ENV),
            Some(OsString::from(CLAUDE_ENABLE_TOOL_SEARCH_DEFAULT))
        );

        // Explicit caller override is preserved verbatim.
        for override_val in ["false", "auto:0", "auto:5"] {
            let DirectRequest::Cli { command, .. } =
                build_request_with_env(Provider::Claude, "claude-opus-4-6", None, "hello", |key| {
                    (key == CLAUDE_ENABLE_TOOL_SEARCH_ENV).then(|| OsString::from(override_val))
                })
                .unwrap()
            else {
                panic!("expected CLI")
            };
            assert_eq!(
                command_env(&command, CLAUDE_ENABLE_TOOL_SEARCH_ENV),
                Some(OsString::from(override_val))
            );
        }

        // Non-Claude providers never receive ENABLE_TOOL_SEARCH.
        for provider in [Provider::Codex, Provider::Agy] {
            let DirectRequest::Cli { command, .. } =
                build_request_with_env(provider, "test-model", None, "hello", |key| {
                    (key == CLAUDE_ENABLE_TOOL_SEARCH_ENV).then(|| OsString::from("true"))
                })
                .unwrap()
            else {
                panic!("expected CLI")
            };
            assert_eq!(command_env(&command, CLAUDE_ENABLE_TOOL_SEARCH_ENV), None);
            assert_eq!(command_env(&command, CLAUDE_MAX_MCP_OUTPUT_TOKENS_ENV), None);
        }
    }

    #[test]
    fn claude_resume_and_continue_supply_non_empty_prompt_and_tool_search() {
        for blank_prompt in [None, Some(""), Some("   \t\n  ")] {
            let DirectRequest::Cli {
                command,
                stdin_prompt,
                ..
            } = build_claude_resume_request_with_env(
                "claude-opus-4-6",
                Some("high"),
                Some("sess_123"),
                blank_prompt,
                |_| None,
            )
            .unwrap()
            else {
                panic!("expected CLI")
            };
            let args: Vec<_> = command.get_args().collect();
            assert!(args.windows(2).any(|w| w == ["--resume", "sess_123"]));
            assert!(!args.contains(&OsStr::new("--no-session-persistence")));
            assert_worker_packet(stdin_prompt.as_deref().unwrap(), DEFAULT_CLAUDE_RESUME_PROMPT);
            assert_eq!(command_env(&command, CLAUDE_MAX_MCP_OUTPUT_TOKENS_ENV),
                Some(OsString::from("12000")));
            assert_eq!(
                command_env(&command, CLAUDE_ENABLE_TOOL_SEARCH_ENV),
                Some(OsString::from(CLAUDE_ENABLE_TOOL_SEARCH_DEFAULT))
            );
        }

        let DirectRequest::Cli {
            command,
            stdin_prompt,
            ..
        } = build_claude_resume_request_with_env(
            "claude-opus-4-6",
            None,
            None,
            Some("Check the build status"),
            |key| (key == CLAUDE_ENABLE_TOOL_SEARCH_ENV).then(|| OsString::from("false")),
        )
        .unwrap()
        else {
            panic!("expected CLI")
        };
        assert!(command.get_args().any(|a| a == OsStr::new("--continue")));
        assert_worker_packet(stdin_prompt.as_deref().unwrap(), "Check the build status");
        assert_eq!(
            command_env(&command, CLAUDE_ENABLE_TOOL_SEARCH_ENV),
            Some(OsString::from("false"))
        );

        for bad_session in ["", "--flag", "bad/id", "has space"] {
            assert!(
                build_claude_resume_request("claude-opus-4-6", None, Some(bad_session), None)
                    .is_err()
            );
        }
        assert!(
            build_claude_resume_request("claude-opus-4-6", None, None, Some("bad\0nul")).is_err()
        );
    }

    #[test]
    fn claude_resume_args_detector_recognizes_flags_and_stops_at_double_dash() {
        assert!(is_claude_resume_args(&["-p", "--resume", "abc"]));
        assert!(is_claude_resume_args(&["-p", "-r", "abc"]));
        assert!(is_claude_resume_args(&["-p", "--resume=abc"]));
        assert!(is_claude_resume_args(&["-p", "--continue"]));
        assert!(is_claude_resume_args(&["-p", "-c"]));
        assert!(!is_claude_resume_args(&["-p", "--model", "opus"]));
        assert!(!is_claude_resume_args(&["-p", "--", "--resume", "abc"]));
    }

    #[test]
    fn validate_model_and_effort_enforces_per_model_extended_tiers() {
        for model in [
            "gpt-6.3-astra",
            "GPT-6.3-ASTRA",
            "gpt-6.2-astra",
            "gpt-6.2-sol",
            "gpt-6.1-terra",
        ] {
            assert!(
                validate_model_and_effort(model, Some("ultra")).is_ok(),
                "{model} ultra"
            );
        }
        assert!(validate_model_and_effort("gpt-6-luna", Some("ultra")).is_err());
        assert!(validate_model_and_effort("gemini-4-neon", Some("ultra")).is_err());

        assert!(validate_model_and_effort("gpt-6.3-astra", Some("persistent")).is_ok());
        assert!(validate_model_and_effort("GPT-6.3-ASTRA", Some("persistent")).is_ok());
        assert!(validate_model_and_effort("gpt-6.2-astra", Some("persistent")).is_err());
        assert!(validate_model_and_effort("gpt-6-luna", Some("persistent")).is_err());

        for model in [
            "claude-opus-5-5",
            "CLAUDE-OPUS-5-5",
            "claude-sonnet-5-5",
            "claude-haiku-5-5",
            "claude-fable-5-2",
        ] {
            assert!(
                validate_model_and_effort(model, Some("ultrathink")).is_ok(),
                "{model} ultrathink"
            );
        }
        assert!(validate_model_and_effort("gemini-4-neon", Some("ultrathink")).is_err());
        assert!(validate_model_and_effort("gpt-6.3-astra", Some("ultrathink")).is_err());
        assert!(
            build_request_with_env(Provider::Codex, "gpt-6-luna", Some("ultra"), "hi", |_| None)
                .is_err()
        );
        assert!(
            build_request_with_env(
                Provider::Agy,
                "gemini-4-neon",
                Some("ultrathink"),
                "hi",
                |_| None
            )
            .is_err()
        );
    }
}
