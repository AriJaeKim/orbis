//! CLI executable, npm shim, workspace and `agy` command resolution for prompt runners.

use super::*;

/// Starts a resolved `exe` with the environment policy of the CLI named `program`.
pub(super) fn cli_command(exe: PathBuf, program: &str) -> Command {
    fw_core::child_env::command(exe, fw_core::child_env::Child::for_program(program))
}

#[cfg(windows)]
pub(super) fn cmd_shim_command(
    cmd_path: &Path,
    args: &[String],
    program: &str,
) -> Result<Command, PromptError> {
    let child = fw_core::child_env::Child::for_program(program);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    crate::windows_spawn::batch_command(cmd_path, &args, child).map_err(|err| {
        if err.kind() == std::io::ErrorKind::InvalidInput {
            PromptError::InvalidInput("invalid path or arguments for CLI shim".into())
        } else {
            PromptError::Unavailable("cli_shell_unavailable".into())
        }
    })
}

pub(crate) const AGY_DEFAULT_MODEL: &str = "gemini-4-neon";
pub(super) const AGY_PRINT_TIMEOUT_MARGIN_SECS: u64 = 8;
pub(super) const AGY_MIN_PRINT_TIMEOUT_SECS: u64 = 10;

pub(super) fn default_user_home_dir() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .or_else(|| std::env::var_os("HOME"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

pub(super) fn is_existing_dir(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path.is_absolute()
        && !has_parent_dir_component(path)
        && fs::metadata(path).is_ok_and(|meta| meta.is_dir())
}

/// Deterministic resolver backing [`resolve_cli_workspace_dir`]:
/// (a) `env_val` (`FW_WORKSPACE_DIR`) if set to an existing non-reparse absolute directory,
/// (b) `<user_home>/Documents` if it exists and is a directory,
/// (c) `<user_home>` if it exists and is a directory.
pub(crate) fn resolve_cli_workspace_dir_from(
    env_val: Option<&OsStr>,
    user_home: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(raw) = env_val.filter(|v| !v.is_empty()) {
        let lossy = raw.to_string_lossy();
        if !lossy.trim().is_empty() {
            let candidate = Path::new(raw);
            if candidate.is_absolute() && validate_dir_path(candidate).is_ok() {
                return Some(candidate.to_path_buf());
            }
        }
    }

    if let Some(home) = user_home.filter(|p| is_existing_dir(p)) {
        let docs = home.join("Documents");
        if is_existing_dir(&docs) {
            return Some(docs);
        }
        return Some(home.to_path_buf());
    }

    None
}

/// Resolve the working directory for spawned CLI prompt runners (`agy`, `claude`, `codex`,
/// `gemini`) so background service runs never inherit `System32`:
/// (a) `FW_WORKSPACE_DIR` if set to an existing non-reparse directory,
/// (b) `<user_home>/Documents` if it exists and is a directory,
/// (c) `<user_home>` if it exists and is a directory.
pub(crate) fn resolve_cli_workspace_dir() -> Option<PathBuf> {
    let env_dir = std::env::var_os(CLI_WORKSPACE_DIR_ENV);
    let user_home = default_user_home_dir();
    resolve_cli_workspace_dir_from(env_dir.as_deref(), user_home.as_deref())
}

pub(super) fn find_agy_executable(path_var: Option<&OsStr>, allow_default_location: bool) -> Option<PathBuf> {
    if let Some(ResolvedCliTarget::Direct(exe)) = resolve_cli_target("agy", path_var) {
        return Some(exe);
    }
    #[cfg(windows)]
    if allow_default_location {
        let local_app_data = std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                default_user_home_dir().map(|h| h.join("AppData").join("Local"))
            });
        if let Some(base) = local_app_data {
            let candidate = base.join("agy").join("bin").join("agy.exe");
            if let Some(canon) = canonical_regular_file(&candidate) {
                return Some(canon);
            }
        }
    }
    let _ = allow_default_location;
    None
}

pub(super) fn normalize_agy_effort(raw: Option<&str>) -> Option<&'static str> {
    match raw?.trim().to_ascii_lowercase().as_str() {
        "low" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        "xhigh" | "max" => Some("xhigh"),
        _ => None,
    }
}

/// Admission and launch must agree on suffixes and explicit effort precedence.
pub(crate) fn agy_cli_target<'a>(
    model: &'a str,
    effort: Option<&str>,
) -> (&'a str, Option<&'static str>) {
    let model = model.trim();
    let (base, suffix) = model
        .rsplit_once('-')
        .filter(|(base, _)| !base.is_empty())
        .and_then(|(base, level)| normalize_agy_effort(Some(level)).map(|e| (base, Some(e))))
        .unwrap_or((model, None));
    let effort = normalize_agy_effort(effort).or(suffix);
    (base, fw_core::direct_cli_runner::agy_effort(base, effort))
}

#[cfg(test)]
pub(crate) fn build_agy_command_args(
    request: &ResolvedPromptRequest,
    timeout: Duration,
) -> Result<(Vec<String>, String), PromptError> {
    build_agy_command_args_for_mode(request, timeout, false)
}

pub(crate) fn build_agy_command_args_for_mode(
    request: &ResolvedPromptRequest,
    timeout: Duration,
    stream_json: bool,
) -> Result<(Vec<String>, String), PromptError> {
    let validated_model = validate_cli_prompt_and_model(request)?;
    let (model, effort) = agy_cli_target(
        validated_model.as_deref().unwrap_or(AGY_DEFAULT_MODEL),
        request.effort.as_deref(),
    );
    let model = model.to_owned();
    let agy_ceiling = cli_activity_hard_ceiling(timeout);
    let print_timeout_s = if timeout.is_zero() { 0 } else {
        agy_ceiling
            .as_secs()
            .saturating_sub(AGY_PRINT_TIMEOUT_MARGIN_SECS)
            .max(AGY_MIN_PRINT_TIMEOUT_SECS)
    };
    let mut args = vec![
        "--output-format".to_owned(),
        if stream_json {
            "stream-json".to_owned()
        } else {
            "json".to_owned()
        },
        "--disable-slash-commands".to_owned(),
        "--mode".to_owned(),
        request.agy_mode.mode.as_str().to_owned(),
        "--print-timeout".to_owned(),
        format!("{print_timeout_s}s"),
        "--model".to_owned(),
        model.clone(),
    ];
    // agy --print cannot display an approval prompt.
    if request.agy_mode.skip_permissions() {
        args.push("--dangerously-skip-permissions".to_owned());
    }
    // A daemon prompt must not attach to a desktop server running in another Windows session.
    #[cfg(windows)]
    args.push("--no-server".to_owned());
    if let Some(eff) = effort {
        args.push("--effort".to_owned());
        args.push(eff.to_owned());
    }
    let effective_prompt = cli_prompt_with_image_names(request)?;
    args.push(format!("--print={effective_prompt}"));
    Ok((args, model))
}

/// Only reply fields count. Provider error messages and denied tool names
/// must never become successful replies or trace details.
pub(super) fn agy_reply_text(obj: &serde_json::Map<String, Value>) -> Option<&str> {
    fn text(obj: &serde_json::Map<String, Value>) -> Option<&str> {
        ["response", "result", "text", "output", "content", "delta", "text_delta"]
            .into_iter()
            .filter_map(|key| obj.get(key))
            .chain(obj.get("message").and_then(|m| m.get("content")))
            .filter_map(Value::as_str)
            .map(str::trim)
            .find(|s| !s.is_empty())
    }
    obj.get("result").and_then(Value::as_object).and_then(text).or_else(|| text(obj))
}

pub(crate) fn parse_agy_json_reply(stdout: &str) -> Result<String, PromptError> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Err(PromptError::Backend(AGY_EMPTY_OUTPUT.into()));
    }
    let parsed: Value = serde_json::from_str(trimmed)
        .or_else(|_| {
            trimmed
                .lines()
                .rev()
                .map(str::trim)
                .find(|line| line.starts_with('{'))
                .ok_or_else(|| serde_json::Error::io(io::Error::new(io::ErrorKind::InvalidData, "no json")))
                .and_then(serde_json::from_str)
        })
        .map_err(|_| PromptError::Backend("agy_bad_json".into()))?;
    let Some(outer_obj) = parsed.as_object() else {
        return Err(PromptError::Backend("agy_bad_json".into()));
    };
    if let Some(error) = cli_runner_io::agy_result_error(outer_obj) {
        return Err(error);
    }
    let raw_reply = agy_reply_text(outer_obj)
        .ok_or_else(|| PromptError::Backend(AGY_EMPTY_REPLY.into()))?;
    Ok(secrets::redact_string(raw_reply))
}
