use super::config::SubprocessRunnerConfig;
use crate::runner::{AgentProvider, CommandPlan, RunnerError};
use fw_core::direct_cli_runner::{
    CLAUDE_ENABLE_TOOL_SEARCH_ENV, ensure_claude_resume_prompt, is_claude_resume_args,
    CLAUDE_DEFAULTS, CLAUDE_MAX_MCP_OUTPUT_TOKENS_ENV, claude_env_value,
};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs,
    path::{Component, Path, PathBuf},
};

/// Provider-specific environment variables allowed through `env_clear()` for a single
/// [`AgentProvider`]. Cross-provider credentials are strictly isolated.
pub(crate) fn provider_allowed_env_vars(provider: AgentProvider) -> &'static [&'static str] {
    match provider {
        AgentProvider::Claude => &[
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_BASE_URL",
            "ANTHROPIC_MODEL",
            "CLAUDE_CONFIG_DIR",
            "CLAUDE_CODE_USE_BEDROCK",
            "CLAUDE_CODE_USE_VERTEX",
            CLAUDE_ENABLE_TOOL_SEARCH_ENV,
            CLAUDE_MAX_MCP_OUTPUT_TOKENS_ENV,
        ],
        AgentProvider::Codex => &[
            "OPENAI_API_KEY",
            "OPENAI_BASE_URL",
            "OPENAI_ORG_ID",
            "OPENAI_PROJECT",
            "CODEX_HOME",
        ],
        AgentProvider::Agy => &[
            "GEMINI_API_KEY",
            "GOOGLE_API_KEY",
            "GOOGLE_CLOUD_PROJECT",
            "GEMINI_HOME",
            "ANTIGRAVITY_APP_DATA_DIR",
            "AGY_HOME",
            "AGY_CONFIG_DIR",
        ],
        AgentProvider::Bonsai => &[
            "BONSAI_API_KEY",
            "BONSAI_BASE_URL",
            "BONSAI_MODEL",
            "BONSAI_HOME",
        ],
        AgentProvider::Freehand => &[
            "FREEHAND_API_KEY",
            "FREEHAND_BASE_URL",
            "FREEHAND_HOME",
            "FREEHAND_CONFIG_DIR",
        ],
    }
}

pub(super) fn sanitize_path_env(raw: &OsStr) -> Option<OsString> {
    let trusted: Vec<PathBuf> = std::env::split_paths(raw)
        .filter(|dir| !dir.as_os_str().is_empty() && dir.is_absolute())
        .collect();
    if trusted.is_empty() {
        None
    } else {
        std::env::join_paths(trusted).ok()
    }
}

pub(crate) fn build_child_env(
    provider: AgentProvider,
    plan_env: &BTreeMap<String, String>,
    lookup: impl Fn(&str) -> Option<OsString>,
) -> BTreeMap<OsString, OsString> {
    let mut env_map = BTreeMap::new();
    for &key in fw_core::child_env::BASELINE_ENV_VARS {
        if let Some(val) = lookup(key) {
            if key.eq_ignore_ascii_case("PATH") {
                if let Some(clean_path) = sanitize_path_env(&val) {
                    env_map.insert(OsString::from(key), clean_path);
                }
            } else {
                env_map.insert(OsString::from(key), val);
            }
        }
    }
    for &key in provider_allowed_env_vars(provider) {
        if let Some(val) = lookup(key) {
            env_map.insert(OsString::from(key), val);
        }
    }
    for (key, val) in plan_env {
        env_map.insert(OsString::from(key), OsString::from(val));
    }
    if provider == AgentProvider::Claude {
        for (key, default) in CLAUDE_DEFAULTS {
            let explicit = env_map.get(OsStr::new(key)).map(OsString::as_os_str);
            env_map.insert(OsString::from(key), claude_env_value(explicit, default));
        }
    }
    env_map
}

pub(super) fn effective_stdin_prompt(plan: &CommandPlan) -> Option<String> {
    if plan.provider == AgentProvider::Claude
        && is_claude_resume_args(&plan.args)
        && plan
            .stdin_prompt
            .as_deref()
            .is_none_or(|prompt| prompt.trim().is_empty())
    {
        return Some(ensure_claude_resume_prompt(plan.stdin_prompt.as_deref()));
    }
    plan.stdin_prompt.clone()
}

pub(super) fn normalized_plan_env(
    env: &BTreeMap<String, String>,
) -> Result<std::borrow::Cow<'_, BTreeMap<String, String>>, RunnerError> {
    #[cfg(windows)]
    {
        // Inherited names are already canonicalized by the child environment allowlists.
        // Keep their OsString values intact, including non-Unicode Windows paths.
        crate::windows_spawn::merge_windows_environment(
            [],
            env.iter()
                .map(|(key, value)| (key.as_str(), value.as_str())),
        )
        .map(std::borrow::Cow::Owned)
        .map_err(|err| RunnerError::InvalidInput(err.to_string()))
    }
    #[cfg(not(windows))]
    Ok(std::borrow::Cow::Borrowed(env))
}

/// Returns `true` when `path` contains a Windows path component that ends with `.` or ` `,
/// or contains an NTFS alternate data stream colon (`:`) outside a drive/verbatim prefix.
#[cfg(windows)]
pub(crate) fn has_invalid_win32_path_component(path: &Path) -> bool {
    path.components().any(|component| match component {
        Component::Normal(part) => {
            let bytes = part.as_encoded_bytes();
            bytes.contains(&b':') || bytes.ends_with(b".") || bytes.ends_with(b" ")
        }
        _ => false,
    })
}

/// Non-Windows stub: NTFS ADS colons and Win32 trailing dot/space stripping do not apply.
#[cfg(not(windows))]
pub(crate) fn has_invalid_win32_path_component(_path: &Path) -> bool {
    false
}

/// Returns the final file name after stripping any NTFS `:stream` suffix (on Windows)
/// and trailing dots/spaces that Win32 strips during path resolution.
pub(crate) fn normalized_win32_file_name(path: &Path) -> Option<&str> {
    let name = path.file_name()?.to_str()?;
    #[cfg(windows)]
    let base = name.split(':').next().unwrap_or(name);
    #[cfg(not(windows))]
    let base = name;
    let stripped = base.trim_end_matches(['.', ' ']);
    (!stripped.is_empty()).then_some(stripped)
}

pub(crate) fn is_forbidden_shell_script(path: &Path) -> bool {
    normalized_win32_file_name(path)
        .and_then(|name| Path::new(name).extension())
        .and_then(OsStr::to_str)
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
}

pub(super) fn is_allowed_env_key(key: &str) -> bool {
    key.starts_with("FW_")
        && key.len() > 3
        && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

pub(super) fn is_allowed_plan_env_key(provider: AgentProvider, key: &str) -> bool {
    is_allowed_env_key(key)
        || (provider == AgentProvider::Claude
            && CLAUDE_DEFAULTS.iter().any(|&(name, _)| {
                key == name || (cfg!(windows) && key.eq_ignore_ascii_case(name))
            }))
}

pub(super) fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && (meta.permissions().mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

pub(crate) fn resolve_bare_program_in_path(
    program: &str,
    path_var: Option<&OsStr>,
) -> Result<PathBuf, RunnerError> {
    let Some(path_var) = path_var else {
        return Err(RunnerError::ExecutionFailed(format!(
            "allowlisted executable '{program}' could not be resolved because PATH is unset"
        )));
    };
    for dir in std::env::split_paths(path_var) {
        if dir.as_os_str().is_empty() || !dir.is_absolute() {
            continue;
        }
        #[cfg(windows)]
        let candidates: Vec<PathBuf> = if program
            .rsplit_once('.')
            .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("exe"))
        {
            vec![dir.join(program)]
        } else {
            vec![dir.join(format!("{program}.exe"))]
        };
        #[cfg(not(windows))]
        let candidates: Vec<PathBuf> = vec![dir.join(program)];

        for candidate in candidates {
            if !is_executable_file(&candidate) {
                continue;
            }
            if let Ok(canonical) = canonicalize_allowed_executable(&candidate)
                && is_executable_file(&canonical)
            {
                return Ok(canonical);
            }
        }
    }
    Err(RunnerError::ExecutionFailed(format!(
        "allowlisted executable '{program}' was not found in trusted absolute PATH directories"
    )))
}

pub(crate) fn canonicalize_allowed_executable(path: &Path) -> Result<PathBuf, RunnerError> {
    if !path.is_absolute() {
        return Err(RunnerError::InvalidInput(format!(
            "configured executable path '{}' must be absolute",
            path.display()
        )));
    }
    if has_invalid_win32_path_component(path) {
        return Err(RunnerError::InvalidInput(format!(
            "executable path '{}' contains a disallowed trailing dot/space or ':' stream specifier",
            path.display()
        )));
    }
    if is_forbidden_shell_script(path) {
        return Err(RunnerError::InvalidInput(format!(
            "shell batch script '{}' (.cmd/.bat) is forbidden for shell-free safety",
            path.display()
        )));
    }
    let canonical = fs::canonicalize(path).map_err(|err| {
        RunnerError::InvalidInput(format!(
            "executable path '{}' could not be canonicalized: {err}",
            path.display()
        ))
    })?;
    if has_invalid_win32_path_component(&canonical) {
        return Err(RunnerError::InvalidInput(format!(
            "executable path '{}' contains a disallowed trailing dot/space or ':' stream specifier",
            canonical.display()
        )));
    }
    if is_forbidden_shell_script(&canonical) {
        return Err(RunnerError::InvalidInput(format!(
            "shell batch script '{}' (.cmd/.bat) is forbidden for shell-free safety",
            canonical.display()
        )));
    }
    if !is_executable_file(&canonical) {
        return Err(RunnerError::InvalidInput(format!(
            "executable path '{}' is not a regular executable file",
            canonical.display()
        )));
    }
    Ok(canonical)
}

pub(super) fn resolve_spawn_target(
    program: &str,
    path: Option<&OsStr>,
    appdata: Option<&OsStr>,
) -> Result<(PathBuf, Option<PathBuf>), RunnerError> {
    #[cfg(windows)]
    {
        use crate::web_host_routes::{ResolvedCliTarget, resolve_cli_target};
        let mut dirs: Vec<_> = path.into_iter().flat_map(std::env::split_paths).collect();
        if let Some(root) = appdata.filter(|root| Path::new(root).is_absolute()) {
            dirs.push(Path::new(root).join("npm"));
        }
        if let Ok(search) = std::env::join_paths(dirs) {
            match resolve_cli_target(program, Some(&search)) {
                Some(ResolvedCliTarget::Direct(exe)) => {
                    return Ok((canonicalize_allowed_executable(&exe)?, None));
                }
                Some(ResolvedCliTarget::NodeScript { node_exe, script }) => {
                    return Ok((canonicalize_allowed_executable(&node_exe)?, Some(script)));
                }
                // Never execute a batch file. A later native executable is still usable.
                _ => {
                    return resolve_bare_program_in_path(program, Some(&search))
                        .map(|exe| (exe, None));
                }
            }
        }
    }
    #[cfg(not(windows))]
    let _ = appdata;
    resolve_bare_program_in_path(program, path).map(|exe| (exe, None))
}

pub(super) fn resolve_program(
    program: &str,
    config: &SubprocessRunnerConfig,
) -> Result<(PathBuf, Option<PathBuf>), RunnerError> {
    match config.program_paths.get(program) {
        Some(configured) => {
            canonicalize_allowed_executable(configured).map(|exe| (exe, None))
        }
        None => resolve_spawn_target(
            program,
            std::env::var_os("PATH").as_deref(),
            std::env::var_os("APPDATA").as_deref(),
        ),
    }
}

pub(super) fn validate_plan_for_spawn(
    plan: &CommandPlan,
    config: &SubprocessRunnerConfig,
) -> Result<(PathBuf, Option<PathBuf>), RunnerError> {
    let program = plan.program.as_str();
    if program.trim().is_empty() || program.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(RunnerError::InvalidInput(
            "program must be non-empty and free of control characters".into(),
        ));
    }
    if plan.args.iter().any(|arg| arg.bytes().any(|b| b == 0)) {
        return Err(RunnerError::InvalidInput(
            "command arguments must not contain NUL bytes".into(),
        ));
    }
    for (key, val) in &plan.env {
        if !is_allowed_plan_env_key(plan.provider, key) {
            return Err(RunnerError::InvalidInput(format!(
                "environment variable '{key}' is not allowed; only FW_* keys are permitted"
            )));
        }
        if val.bytes().any(|b| b == 0) {
            return Err(RunnerError::InvalidInput(format!(
                "environment variable '{key}' value must not contain NUL bytes"
            )));
        }
    }

    let program_path = Path::new(program);
    if has_invalid_win32_path_component(program_path) {
        return Err(RunnerError::InvalidInput(format!(
            "program '{program}' contains a disallowed trailing dot/space or ':' stream specifier"
        )));
    }
    if is_forbidden_shell_script(program_path) {
        return Err(RunnerError::InvalidInput(format!(
            "shell batch script '{program}' (.cmd/.bat) is forbidden for shell-free safety"
        )));
    }

    let is_bare_name =
        !program.contains('/') && !program.contains('\\') && !program_path.is_absolute();
    if is_bare_name {
        if config
            .allowed_programs
            .iter()
            .any(|allowed| allowed == program)
        {
            return resolve_program(program, config);
        }
        return Err(RunnerError::InvalidInput(format!(
            "program '{program}' is not in the subprocess runner allowlist"
        )));
    }

    if program_path.is_absolute() {
        let canonical_requested = canonicalize_allowed_executable(program_path)?;
        let allowed_match = config
            .allowed_programs
            .iter()
            .filter_map(|entry| {
                let p = Path::new(entry);
                if p.is_absolute() {
                    canonicalize_allowed_executable(p).ok()
                } else {
                    None
                }
            })
            .chain(
                config
                    .program_paths
                    .iter()
                    .filter(|(name, _)| {
                        !name.contains(['/', '\\'])
                            && !Path::new(name).is_absolute()
                            && config.allowed_programs.contains(name)
                    })
                    .filter_map(|(_, path)| canonicalize_allowed_executable(path).ok()),
            )
            .any(|allowed_canonical| allowed_canonical == canonical_requested);
        if allowed_match {
            return Ok((canonical_requested, None));
        }
        return Err(RunnerError::InvalidInput(format!(
            "program '{program}' is not in the subprocess runner allowlist"
        )));
    }

    Err(RunnerError::InvalidInput(format!(
        "relative executable path '{program}' is not allowed; use an allowlisted bare name or canonical absolute path"
    )))
}
